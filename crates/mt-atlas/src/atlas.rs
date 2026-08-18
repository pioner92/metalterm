//! The glyph atlas: a coverage texture plus the table the vertex shader indexes.
//!
//! The atlas stores **coverage**, not colour. Colour is per-instance (RENDERER §2).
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
        let baseline = (self.grid_set().primary().baseline() * self.grid_set().primary().scale()).round();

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
            let Some(raster) = self.rasterizer.rasterize(self.grid_set().primary(), glyph, 0) else {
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

        let Some(raster) = self
            .rasterizer
            .rasterize(self.face_sets[usize::from(set)].font(font), glyph, key.bucket)
        else {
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
mod tests {
    use super::*;

    fn atlas() -> Atlas {
        Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
    }

    /// The third combining mark has to reach a **glyph**, not merely a cell.
    ///
    /// `MAX_MARKS` and `MAX_CLUSTER_PARTS` are two constants in two crates that must move
    /// together, and the failure when they do not is silent: the cell keeps a mark the
    /// cluster key drops, so the buffer holds text the screen never shows. A test on the
    /// cell alone would pass in exactly that state, which is why this one asks the atlas.
    ///
    /// Distinctness is the property, not the index's value: three stacked accents must
    /// rasterise to something other than the same base with two, or the third was thrown
    /// away somewhere between the cell and the texture.
    #[test]
    fn a_third_combining_mark_reaches_the_atlas() {
        let mut atlas = atlas();
        let two = atlas.index_for_cluster('e', &['\u{0300}', '\u{0301}'], Style::Regular, 0);
        let three =
            atlas.index_for_cluster('e', &['\u{0300}', '\u{0301}', '\u{0302}'], Style::Regular, 0);
        assert_ne!(two, BLANK_INDEX, "base plus two marks drew nothing");
        assert_ne!(three, BLANK_INDEX, "base plus three marks drew nothing");
        assert_ne!(
            two, three,
            "base+3 rasterised to the same picture as base+2 — the third mark never reached \
             the cluster key (MAX_CLUSTER_PARTS too small for MAX_MARKS + 1)"
        );
    }

    /// Box drawing must not reach the font cascade at all. The check is on the entry's
    /// size: the font's `│` is 22.8 pt of ink in a 24 pt cell, so a picture that is
    /// exactly the cell plus its border can only have come from the synthesiser.
    #[test]
    fn a_box_character_is_synthesised_at_the_cell_size() {
        let mut atlas = atlas();
        let index = atlas.index_for('│', Style::Regular, 0);
        assert_ne!(index, BLANK_INDEX, "`│` drew nothing");
        let entry = atlas.entries()[index as usize];
        let font = atlas.font();
        let cell = [
            (font.cell_width() * font.scale()).ceil() as f32 + 2.0,
            (font.cell_height() * font.scale()).ceil() as f32 + 2.0,
        ];
        assert_eq!(
            entry.size, cell,
            "`│` is {:?}, not the cell {cell:?} — it came from the font",
            entry.size
        );
    }

    /// The quad has to start at the cell's top edge, not at the ink's. Getting this
    /// wrong shifts every box glyph by a few pixels and no coverage test would see it.
    #[test]
    fn a_synthesised_quad_starts_at_the_cell_top() {
        let mut atlas = atlas();
        let index = atlas.index_for('─', Style::Regular, 0);
        let entry = atlas.entries()[index as usize];
        let baseline_px = atlas.font().baseline() * atlas.font().scale();
        assert_eq!(
            entry.offset,
            [-1.0, -(baseline_px as f32) - 1.0],
            "the cell top is a baseline above the pen, less the one-pixel border"
        );
    }

    /// Subpixel variants would be waste: the picture is cell-sized and the pen is always
    /// a whole pixel, so all three buckets have to be one entry.
    #[test]
    fn a_box_character_has_no_subpixel_variants() {
        let mut atlas = atlas();
        let first = atlas.index_for('┼', Style::Regular, 0);
        for bucket in 1..SUBPIXEL_BUCKETS {
            assert_eq!(atlas.index_for('┼', Style::Regular, bucket), first);
        }
        assert_eq!(
            atlas.index_for('┼', Style::Bold, 0),
            first,
            "weight cannot change a shape the font never supplied — programs ask for a \
             heavy rule with `┃`, not with SGR 1"
        );
    }

    #[test]
    fn box_characters_are_rasterized_once_and_kept_apart() {
        let mut atlas = atlas();
        let before = atlas.rasterized();
        let vertical = atlas.index_for('│', Style::Regular, 0);
        let horizontal = atlas.index_for('─', Style::Regular, 0);
        assert_ne!(vertical, horizontal);
        assert_eq!(atlas.rasterized(), before + 2);
        assert_eq!(atlas.index_for('│', Style::Regular, 0), vertical);
        assert_eq!(atlas.rasterized(), before + 2, "the second ask re-rasterized");
    }

    /// A second size class draws its own bitmaps. Without `set` in the key the 10 pt UI
    /// text would be handed the grid's pictures, which is the same bug the field was
    /// added for.
    #[test]
    fn each_size_class_gets_its_own_box_bitmaps() {
        let mut atlas = atlas();
        let ui = atlas.add_face_set(FontSet::new(10.0, 2.0).expect("no usable monospace font"));
        let grid = atlas.index_for('│', Style::Regular, 0);
        let small = atlas.index_for_in(ui, '│', Style::Regular, 0);
        assert_ne!(grid, small);
        assert!(
            atlas.entries()[small as usize].size[1] < atlas.entries()[grid as usize].size[1],
            "the 10 pt cell is shorter than the 15 pt one"
        );
    }

    /// The UI text of OUTPUT_ELEMENTS — pill labels at 10 pt, captions at 9.5 — is a
    /// second size in the *same* texture. A second `Atlas` would mean a second 16 MB
    /// allocation and a second fragment-texture binding, which one draw cannot have.
    #[test]
    fn a_second_face_set_rasterizes_the_same_character_at_its_own_size() {
        let mut atlas = atlas();
        let ui = atlas.add_face_set(FontSet::new(10.0, 2.0).unwrap());
        assert_ne!(ui, 0, "the grid keeps set 0");

        let grid_index = atlas.index_for('M', Style::Regular, 0);
        let ui_index = atlas.index_for_in(ui, 'M', Style::Regular, 0);

        assert_ne!(
            grid_index, ui_index,
            "one entry per (set, font, glyph, bucket) — without `set` in the key the \
             10 pt 'M' would hand back the 15 pt picture"
        );
        let entries = atlas.entries();
        assert!(
            entries[ui_index as usize].size[1] < entries[grid_index as usize].size[1],
            "the 10 pt 'M' must rasterize shorter than the 15 pt one: {:?} vs {:?}",
            entries[ui_index as usize].size,
            entries[grid_index as usize].size
        );
    }

    /// The size-class table belongs to the atlas, so two callers asking for the same
    /// 10 pt label face get the **same** class.
    ///
    /// This is the whole of the shared-atlas invariant for element text: one `Atlas` is
    /// shared by every terminal at a font size, and a table kept per caller had each tab
    /// opening its own `FontSet` and rasterizing its own copies of the same glyphs into
    /// the one sheet. Repeated asks also had nowhere to stop, and the id is a `u8`.
    #[test]
    fn a_size_class_is_opened_once_however_many_callers_ask() {
        let mut atlas = atlas();
        let first = atlas.face_set_for(10.0, 0.3).expect("no usable face");
        let sets = atlas.face_sets.len();

        for _ in 0..300 {
            assert_eq!(atlas.face_set_for(10.0, 0.3).unwrap(), first);
        }
        assert_eq!(
            atlas.face_sets.len(),
            sets,
            "asking again opened another class; 300 asks would have overflowed the id"
        );

        assert_ne!(
            atlas.face_set_for(9.5, 0.3).unwrap(),
            first,
            "a different size has to be a different class"
        );
        assert_ne!(
            atlas.face_set_for(10.0, 0.0).unwrap(),
            first,
            "a different weight has to be a different class"
        );
    }

    /// A set id this atlas does not have must not panic mid-frame.
    #[test]
    fn an_unknown_size_class_falls_back_to_the_grid() {
        let atlas = atlas();
        assert_eq!(
            atlas.face_set(200).primary().size(),
            atlas.font().size(),
            "an out-of-range class did not fall back to the grid's own"
        );
    }

    /// Asking twice must not rasterize twice — the second set is memoized like the
    /// first, or every element redraw would repack the atlas.
    #[test]
    fn a_second_face_set_memoizes_like_the_first() {
        let mut atlas = atlas();
        let ui = atlas.add_face_set(FontSet::new(10.0, 2.0).unwrap());

        let first = atlas.index_for_in(ui, 'M', Style::Regular, 0);
        let before = atlas.rasterized();
        let second = atlas.index_for_in(ui, 'M', Style::Regular, 0);

        assert_eq!(first, second);
        assert_eq!(before, atlas.rasterized(), "the second ask rasterized again");
    }

    /// The size class is free: `font` + `glyph` + `bucket` is 5 bytes in a struct that
    /// aligns to 2, so `set` lands in padding that was already being paid for.
    #[test]
    fn the_size_class_costs_no_bytes_in_the_key() {
        assert_eq!(size_of::<GlyphKey>(), 6);
        assert_eq!(align_of::<GlyphKey>(), 2);
    }

    #[test]
    fn index_zero_is_a_zero_sized_blank() {
        let a = atlas();
        assert_eq!(a.entries()[BLANK_INDEX as usize].size, [0.0, 0.0]);
    }

    #[test]
    fn a_glyph_is_rasterized_once_and_then_cached() {
        let mut a = atlas();
        let first = a.index_for('M', Style::Regular, 0);
        assert_ne!(first, BLANK_INDEX);
        assert_eq!(a.rasterized(), 1);
        assert_eq!(a.index_for('M', Style::Regular, 0), first, "second lookup must hit the cache");
        assert_eq!(a.rasterized(), 1, "second lookup rasterized again");
    }

    #[test]
    fn each_subpixel_bucket_gets_its_own_entry() {
        let mut a = atlas();
        let indices: Vec<u32> = (0..SUBPIXEL_BUCKETS).map(|b| a.index_for('M', Style::Regular, b)).collect();
        let unique: std::collections::HashSet<_> = indices.iter().collect();
        assert_eq!(unique.len(), SUBPIXEL_BUCKETS as usize, "buckets share an entry");
    }

    #[test]
    fn buckets_wrap_rather_than_panicking() {
        let mut a = atlas();
        assert_eq!(a.index_for('M', Style::Regular, 0), a.index_for('M', Style::Regular, SUBPIXEL_BUCKETS));
    }

    /// A full atlas used to be permanent: the miss was cached as a blank, so every
    /// character first seen after exhaustion drew nothing for the rest of the session
    /// and nothing ever recovered.
    #[test]
    fn a_full_atlas_recovers_after_a_reset() {
        // Small enough that a handful of glyphs fills it.
        let mut a = Atlas::with_size(FontSet::new(15.0, 2.0).unwrap(), 64);

        let mut filled = false;
        for c in '!'..='~' {
            a.index_for(c, Style::Regular, 0);
            if a.is_full() {
                filled = true;
                break;
            }
        }
        assert!(filled, "a 64² atlas should not hold all of ASCII");

        // The defining symptom: a *new* character now draws blank, permanently.
        assert_eq!(a.index_for('W', Style::Regular, 0), BLANK_INDEX);

        let before = a.generation();
        a.reset();
        assert_eq!(a.generation(), before + 1, "the reset must be observable");
        assert!(!a.is_full());

        assert_ne!(
            a.index_for('W', Style::Regular, 0),
            BLANK_INDEX,
            "the glyph is still blank after a reset — the miss was cached through it"
        );
    }

    #[test]
    fn a_reset_voids_every_index_it_had_handed_out() {
        let mut a = atlas();
        let m = a.index_for('M', Style::Regular, 0);
        let w = a.index_for('W', Style::Regular, 0);
        assert_ne!(m, w);

        a.reset();
        assert_eq!(a.entries().len(), 1, "only the blank entry should survive");

        // Renumbered from scratch, so a stale index would now name a different picture.
        assert_eq!(a.index_for('W', Style::Regular, 0), m);
    }

    #[test]
    fn a_reset_re_queues_the_uploads_for_what_is_asked_for_again() {
        let mut a = atlas();
        a.index_for('M', Style::Regular, 0);
        a.take_uploads();
        assert!(!a.has_uploads());

        a.reset();
        a.index_for('M', Style::Regular, 0);
        assert!(
            a.has_uploads(),
            "after a reset the texture is stale, so the glyph must be re-uploaded"
        );
    }

    #[test]
    fn a_space_resolves_to_blank() {
        let mut a = atlas();
        assert_eq!(a.index_for(' ', Style::Regular, 0), BLANK_INDEX);
    }

    /// A character the primary family lacks used to resolve to a blank. With the
    /// cascade in place it must reach a font that has it — that is the whole feature.
    #[test]
    fn a_character_outside_the_primary_family_still_gets_a_picture() {
        let mut a = atlas();
        let cjk = a.index_for('中', Style::Regular, 0);
        assert_ne!(cjk, BLANK_INDEX, "CJK fell through to a blank");

        let entry = a.entries()[cjk as usize];
        assert!(
            entry.size[0] > 0.0 && entry.size[1] > 0.0,
            "the fallback glyph packed an empty box"
        );
    }

    /// Glyph ids are per-font. The same id in two fonts must not collide in the table.
    #[test]
    fn two_fonts_sharing_a_glyph_id_get_separate_entries() {
        let mut a = atlas();
        let m = a.index_for('M', Style::Regular, 0);
        let cjk = a.index_for('中', Style::Regular, 0);
        assert_ne!(m, cjk);

        // Same id, different font: distinct keys, so distinct entries.
        let latin_font = a.fonts_mut().resolve('M', Style::Regular).unwrap();
        let cjk_font = a.fonts_mut().resolve('中', Style::Regular).unwrap();
        assert_ne!(latin_font.font, cjk_font.font);
        assert_eq!(a.index_for_glyph(latin_font.font, latin_font.glyph, 0), m);
        assert_eq!(a.index_for_glyph(cjk_font.font, cjk_font.glyph, 0), cjk);
    }

    /// A cluster is one picture, cached like any other, and distinct from its base.
    #[test]
    fn a_combining_mark_produces_its_own_entry() {
        let mut a = atlas();
        let plain = a.index_for('e', Style::Regular, 0);
        let accented = a.index_for_cluster('e', &['\u{0301}', '\0'], Style::Regular, 0);
        assert_ne!(accented, BLANK_INDEX);
        assert_ne!(accented, plain, "the accent was dropped");
        assert_eq!(
            a.index_for_cluster('e', &['\u{0301}', '\0'], Style::Regular, 0),
            accented,
            "second lookup must hit the cluster cache"
        );
    }

    #[test]
    fn a_cluster_with_no_marks_is_the_plain_glyph() {
        let mut a = atlas();
        let plain = a.index_for('e', Style::Regular, 0);
        assert_eq!(
            a.index_for_cluster('e', &['\0', '\0'], Style::Regular, 0),
            plain
        );
    }

    /// Bold and regular are different fonts, so they must not share a cache entry.
    #[test]
    fn bold_and_regular_get_separate_pictures_when_the_family_has_both() {
        let mut a = atlas();
        let regular = a.index_for('M', Style::Regular, 0);
        let bold = a.index_for('M', Style::Bold, 0);
        let same_font = a.fonts_mut().resolve('M', Style::Regular).unwrap().font
            == a.fonts_mut().resolve('M', Style::Bold).unwrap().font;
        if same_font {
            eprintln!("family has no separate bold cut; skipping");
            return;
        }
        assert_ne!(regular, bold, "bold reused the regular picture");
    }

    #[test]
    fn uploads_are_produced_once_and_drained() {
        let mut a = atlas();
        a.index_for('M', Style::Regular, 0);
        a.index_for('W', Style::Regular, 0);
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
        assert_eq!(a.pack_failures(), 0, "ASCII should never fill a 4096² atlas");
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
mod family_fallback {
    use super::*;

    /// Every printable ASCII except the space, which is legitimately blank.
    fn ink_per_char(fonts: FontSet) -> Vec<(char, u32)> {
        let mut atlas = Atlas::new(fonts);
        let mut out = Vec::new();
        for c in '!'..='~' {
            let index = atlas.index_for(c, Style::Regular, 0);
            let ink: u32 = atlas
                .take_uploads()
                .iter()
                .flat_map(|u| u.coverage.iter())
                .map(|&v| u32::from(v))
                .sum();
            out.push((c, if index == BLANK_INDEX { 0 } else { ink }));
        }
        out
    }

    #[test]
    fn an_uninstalled_family_still_draws_every_printable_character() {
        let fonts = FontSet::preferred(Some("NoSuchFontFamilyXYZ"), 14.0, 2.0)
            .expect("the fallback produced no font set at all — this is the blank grid");
        println!(
            "'NoSuchFontFamilyXYZ' resolved to {}",
            fonts.primary().family()
        );
        let blank: Vec<char> = ink_per_char(fonts)
            .into_iter()
            .filter(|&(_, ink)| ink == 0)
            .map(|(c, _)| c)
            .collect();
        assert!(
            blank.is_empty(),
            "an uninstalled `font.family` left {} of 94 printable characters with no ink: \
              {blank:?}",
            blank.len()
        );
    }

    /// The other failure mode reaches the pictures too — misaligned, never blank.
    #[test]
    fn a_proportional_family_still_draws_every_printable_character() {
        if Font::with_family("Helvetica", 14.0, 2.0).is_err() {
            eprintln!("Helvetica unavailable; skipping");
            return;
        }
        let fonts = FontSet::preferred(Some("Helvetica"), 14.0, 2.0).expect("Helvetica opened");
        assert_eq!(
            fonts.primary().family(),
            "Helvetica",
            "the proportional face was not the one the set was built from, so this test is \
              measuring the design font again"
        );
        let blank: Vec<char> = ink_per_char(fonts)
            .into_iter()
            .filter(|&(_, ink)| ink == 0)
            .map(|(c, _)| c)
            .collect();
        assert!(
            blank.is_empty(),
            "a proportional `font.family` left {} of 94 printable characters with no ink: \
              {blank:?}",
            blank.len()
        );
    }

}

#[cfg(test)]
mod subpixel_question {
    use super::*;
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
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
        let cell_w = atlas.font().cell_width() * 2.0;
        for col in 0..80u16 {
            let (_, bucket) = Atlas::split_pen(PAD_X + f64::from(col) * cell_w);
            atlas.index_for('M', Style::Regular, bucket);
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
        let mut atlas = Atlas::new(FontSet::new(15.0, 2.0).unwrap());

        let buckets = Atlas::reachable_buckets(PAD_X, cell_w, 200);
        atlas.warm_buckets('!'..='~', &buckets);
        let reachable = atlas.rasterized();

        let mut naive = Atlas::new(FontSet::new(15.0, 2.0).unwrap());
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

    fn atlas() -> Atlas {
        Atlas::new(FontSet::new(15.0, 2.0).expect("no usable monospace font"))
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
mod capacity_question {
    use super::*;

    /// The shipped default terminal size — `mt_core::settings`'s `Field::FontSize` default,
    /// **not** the 15.0 the golden tests happen to construct — on a Retina backing scale.
    /// The setting's range is 10.0–20.0 in half-point steps.
    const GRID_PT: f64 = 14.0;
    const SCALE: f64 = 2.0;

    /// Every subpixel bucket a layout can reach — the 3× multiplier, assumed rather than
    /// measured in every discussion of atlas pressure so far.
    const ALL_BUCKETS: [u8; 3] = [0, 1, 2];

    struct Reading {
        occupancy: f32,
        /// Pictures the sheet held when the counter first moved — the capacity, exact
        /// rather than interpolated, because the counter is read after every key.
        entries_at_first_failure: Option<usize>,
    }

    fn grid_atlas() -> Atlas {
        Atlas::new(FontSet::new(GRID_PT, SCALE).expect("no usable monospace font"))
    }

    /// Asks for every `(char, style, bucket)` in the population and reads the counter after
    /// each, so the count at the *first* miss is exact rather than interpolated.
    fn feed(
        a: &mut Atlas,
        chars: impl IntoIterator<Item = char>,
        styles: &[Style],
        buckets: &[u8],
    ) -> Reading {
        let before = a.pack_failures();
        let mut at_first = None;
        for c in chars {
            for &style in styles {
                for &bucket in buckets {
                    a.index_for(c, style, bucket);
                    if at_first.is_none() && a.pack_failures() > before {
                        // Minus the blank at index 0, which is never packed.
                        at_first = Some(a.entries().len() - 1);
                    }
                }
            }
            // The pending queue holds every coverage bitmap until a caller drains it; the
            // renderer drains it every frame and this measurement is not about that memory.
            a.take_uploads();
        }
        Reading {
            occupancy: a.occupancy(),
            entries_at_first_failure: at_first,
        }
    }

    fn ascii() -> impl Iterator<Item = char> {
        ' '..='~'
    }

    /// Latin-1, Latin Extended-A, Greek and Cyrillic: everything a European working day and
    /// a `LANG`-aware program put on screen.
    fn european() -> impl Iterator<Item = char> {
        ('\u{a0}'..='\u{17f}').chain('\u{370}'..='\u{4ff}')
    }

    /// Box drawing, blocks and geometric shapes — the TUI frame alphabet. Synthesised rather
    /// than rasterised (`atlas.rs:494`), so one picture per character and no bucket variants.
    fn tui_frames() -> impl Iterator<Item = char> {
        '\u{2500}'..='\u{259f}'
    }

    /// Every CJK Unified Ideograph. Not a session — a **ceiling**: 20 992 distinct hanzi is
    /// more than any hour of reading can put on a screen, and a Chinese newspaper corpus
    /// runs to about 3 000 distinct characters.
    fn every_ideograph() -> impl Iterator<Item = char> {
        '\u{4e00}'..='\u{9fff}'
    }

    /// The 3× multiplier is a property of the **cell width**, and it decides everything
    /// downstream: at an integral device-pixel cell only bucket 0 is ever asked for, so the
    /// same session costs a third of the atlas at one setting and three times as much half a
    /// point away.
    ///
    /// `grid.rs:651` computes `cell_w = font.cell_width() * scale` and `:684` floors `pad_x`
    /// to a whole pixel, so the reachability question is answerable inside this crate. Swept
    /// over the setting's whole range rather than sampled, because the cheap sizes are not
    /// where anyone would guess.
    #[test]
    fn how_many_subpixel_buckets_a_real_layout_reaches() {
        let mut cheap = Vec::new();
        let mut steps = 0;
        for i in 0..=20 {
            let pt = 10.0 + f64::from(i) * 0.5;
            let fonts = FontSet::new(pt, SCALE).expect("no usable monospace font");
            let cell_w = fonts.primary().cell_width() * SCALE;
            let buckets = Atlas::reachable_buckets(24.0, cell_w, 200);
            steps += 1;
            if buckets.len() == 1 {
                cheap.push(pt);
            }
            println!(
                "{pt:>5} pt @ {SCALE}x · cell_w {cell_w:>8.4} px · buckets reached {:?} ({}){}",
                buckets,
                buckets.len(),
                if pt == GRID_PT { "  <- shipped default" } else { "" }
            );
        }
        println!("{} of {steps} settable sizes reach one bucket: {cheap:?}", cheap.len());
        assert!(
            Atlas::reachable_buckets(
                24.0,
                FontSet::new(GRID_PT, SCALE).unwrap().primary().cell_width() * SCALE,
                200
            )
            .len()
                == 3,
            "the shipped default no longer reaches three buckets — every atlas-pressure figure \
             in this crate's measurements was taken against the three-bucket case"
        );
    }

    /// The four sizes that bound the answer: the setting's floor (cheapest — smallest glyphs
    /// *and* on the one-bucket side of the cliff), the shipped default, the half-point
    /// neighbour that drops to one bucket, and the largest three-bucket size, which is the
    /// worst case the setting can be put into.
    const SIZES: [f64; 4] = [10.0, GRID_PT, 15.0, 19.5];

    const ALL_STYLES: [Style; 4] = [
        Style::Regular,
        Style::Bold,
        Style::Italic,
        Style::BoldItalic,
    ];

    /// The buckets a layout at this size on a Retina backing actually asks for
    /// (`grid.rs:651`, `:684`), rather than the three the key has room for.
    fn reachable_at(pt: f64) -> Vec<u8> {
        let fonts = FontSet::new(pt, SCALE).expect("no usable monospace font");
        Atlas::reachable_buckets(24.0, fonts.primary().cell_width() * SCALE, 200)
    }

    /// The positive control **and** the capacity number.
    ///
    /// It must be taken at the production 4096²: shelf waste does not scale, so the 64² fill
    /// in `a_full_atlas_recovers_after_a_reset` proves the counter moves and licenses no
    /// capacity figure. The population is every rasterisable plane-0 character in four
    /// styles and three buckets — an order of magnitude past any session — so "not full"
    /// here would be an instrument failure, not a finding.
    ///
    /// Swept on 2026-08-17, R8 4096², release: **29 905** pictures at the 14 pt default,
    /// 38 830 at 11.5 pt, 34 053 at 13 pt, 26 620 at 15 pt, 19 503 at 18 pt — each at 77–79%
    /// packed area, so the shelf packer wastes 21–23% and capacity scales with bitmap area as
    /// expected. Only the default is kept here: the others cost 10 s of gate time to re-derive
    /// a number that moves only when the packer does.
    #[test]
    fn how_many_pictures_the_sheet_holds() {
        let mut a = grid_atlas();
        let population = ('\u{0}'..='\u{d7ff}').chain('\u{f900}'..='\u{ffff}');
        let r = feed(&mut a, population, &ALL_STYLES, &ALL_BUCKETS);
        let held = r
            .entries_at_first_failure
            .expect("the flood did not fill a 4096² atlas — the instrument is blind (METHOD §6)");
        println!(
            "{GRID_PT} pt @ {SCALE}x · sheet holds {held:>6} pictures · {:.1}% packed area at \
             the fill · shelf waste {:.1}%",
            r.occupancy * 100.0,
            100.0 - r.occupancy * 100.0
        );
        assert!(
            held > 24_000,
            "the sheet went from 29 905 pictures to {held} — the packer lost a fifth of its \
             capacity"
        );
    }

    /// The one number the paging decision turns on: **how many distinct ideographs a session
    /// can put on screen before the sheet is full**, on top of a full Latin working day.
    ///
    /// Compare it against what a session can plausibly show. A Chinese newspaper corpus runs
    /// to ~3 000 distinct characters; the Jōyō kanji are 2 136; 20 992 is the whole block and
    /// nothing displays it.
    #[test]
    fn how_many_distinct_ideographs_fit_on_top_of_a_latin_day() {
        for &pt in &SIZES {
            let buckets = reachable_at(pt);
            let mut a = Atlas::new(FontSet::new(pt, SCALE).expect("no usable monospace font"));
            feed(&mut a, ascii(), &ALL_STYLES, &buckets);
            feed(&mut a, european(), &ALL_STYLES, &buckets);
            feed(&mut a, tui_frames(), &[Style::Regular], &[0]);
            let latin = a.entries().len() - 1;

            let mut hanzi = 0usize;
            for c in every_ideograph() {
                for &bucket in &buckets {
                    a.index_for(c, Style::Regular, bucket);
                }
                a.take_uploads();
                if a.is_full() {
                    break;
                }
                hanzi += 1;
            }
            let held = a.entries().len() - 1;
            println!(
                "{pt:>5} pt · {} bucket(s) · Latin day {latin:>5} pictures · then {hanzi:>6} \
                 distinct ideographs before the first blank · {held:>6} pictures · {:.1}% packed",
                buckets.len(),
                a.occupancy() * 100.0,
            );
            // A newspaper corpus is ~3 000 distinct characters and the Jōyō kanji are 2 136,
            // so a size that cannot hold 2 000 on top of a Latin day would be blanking
            // characters in ordinary reading rather than under a flood.
            assert!(
                hanzi >= 2_000,
                "at {pt} pt only {hanzi} distinct ideographs fit on top of a Latin working day; \
                 the tightest size measured 2 199 at 19.5 pt on 2026-08-17, so this is a real \
                 loss of capacity rather than a floor set too high"
            );
        }
    }

    /// What the recovery path has to re-rasterise, which is the number that decides whether
    /// the existing whole-atlas repack (`mt-gpu/src/renderer.rs:5086-5099`) is adequate or
    /// thrashes: a reset voids everything, and the next frames repack **what is on screen**,
    /// not what the session has ever shown.
    /// A repack thrashes if one screen's own working set does not fit, so the screen is
    /// sized from the largest display this app runs on — a 5 K 27" at 5120 × 2880 device
    /// pixels, full screen — and **every cell is a different ideograph**, which no page of
    /// real text is: a 7 000-character page of Chinese carries perhaps 2 000 distinct.
    #[test]
    fn what_one_screenful_costs_after_a_reset() {
        for &pt in &SIZES {
            let buckets = reachable_at(pt);
            let fonts = FontSet::new(pt, SCALE).expect("no usable monospace font");
            let (cell_w, cell_h) = (
                fonts.primary().cell_width() * SCALE,
                fonts.primary().cell_height() * SCALE,
            );
            let cols = (5120.0 / cell_w).floor() as usize;
            let rows = (2880.0 / cell_h).floor() as usize;
            // An ideograph is double-width, so a full screen of them is half the columns.
            let cells = cols / 2 * rows;

            // 100% is the impossible bound; a page of running Chinese text is nearer 30%
            // distinct, and that is the working set a repack actually has to hold.
            for pct in [100usize, 30] {
                let distinct = cells * pct / 100;
                let mut a = Atlas::new(FontSet::new(pt, SCALE).expect("no usable monospace font"));
                a.warm_buckets(' '..='~', &buckets);
                feed(
                    &mut a,
                    every_ideograph().take(distinct),
                    &[Style::Regular],
                    &buckets,
                );
                println!(
                    "{pt:>5} pt · 5K full screen {cols:>3}×{rows:<2} · {pct:>3}% distinct = \
                     {distinct:>5} ideographs + warmed ASCII = {:>6} pictures · {:>5.1}% packed \
                     · misses {}",
                    a.entries().len() - 1,
                    a.occupancy() * 100.0,
                    a.pack_failures(),
                );
                if pct == 30 {
                    assert_eq!(
                        a.pack_failures(),
                        0,
                        "at {pt} pt a realistic screenful alone fills the sheet — a repack \
                         cannot recover it and the atlas would thrash"
                    );
                }
            }
        }
    }
}

/// `R9k-01`: the colour glyph path — detection, the separate store, and the guarantee
/// the row was accepted on.
///
/// The acceptance property is a **guard, not a promise**: a session that draws no emoji
/// must allocate no colour store at all and its glyph memory must be what it was before
/// this path existed. That is measurable with counts, which is why it is a test rather
/// than a paragraph.
#[cfg(test)]
mod colour_glyphs {
    use super::*;

    const PT: f64 = 14.0;
    const SCALE: f64 = 2.0;

    fn atlas() -> Atlas {
        Atlas::new(FontSet::new(PT, SCALE).expect("no usable monospace font"))
    }

    /// The emoji CoreText's cascade finds for `c`, or `None` on a machine without one.
    fn colour_face(a: &mut Atlas, c: char) -> Option<FontId> {
        let resolved = a.fonts_mut().resolve(c, Style::Regular)?;
        a.fonts()
            .font(resolved.font)
            .is_colour()
            .then_some(resolved.font)
    }

    /// Part 1. The face is asked, not guessed from its family name — `is_colour` has to
    /// answer `true` for the emoji face and `false` for the grid's own.
    #[test]
    fn coretext_names_the_emoji_face_as_a_colour_face() {
        let mut a = atlas();
        assert!(
            !a.fonts().primary().is_colour(),
            "the grid's metrics face must not be a colour face"
        );
        let Some(font) = colour_face(&mut a, '🔥') else {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        };
        assert!(a.fonts().font(font).is_colour());
    }

    /// **The acceptance property.** A session that draws no emoji allocates no colour
    /// store, and its glyph memory is byte-identical to what it was before this path
    /// existed: the same pictures, the same table, the same sheet.
    #[test]
    fn an_atlas_that_draws_no_colour_glyph_allocates_no_colour_store() {
        let mut a = atlas();
        // A Latin day plus box drawing and CJK — everything but emoji.
        a.warm_buckets(
            (' '..='~').chain("─│┌┐└┘├┤┬┴┼█▀▄".chars()).chain("中文字".chars()),
            &[0, 1, 2],
        );
        assert!(!a.has_colour_page(), "a page was opened without a colour glyph");
        assert_eq!(a.colour_page_bytes(), 0, "the colour store cost bytes");
        assert_eq!(a.colour_pictures(), 0);
        assert!(a.take_colour_uploads().is_empty());
        assert!(
            a.entries().iter().all(|e| size_of_val(e) == 32),
            "GlyphEntry grew; every glyph in the table pays for it"
        );
    }

    /// A reset does not conjure one either — the page stays `None` for a session that
    /// never had one.
    #[test]
    fn a_reset_leaves_a_colourless_atlas_colourless() {
        let mut a = atlas();
        a.warm_buckets(" abc".chars(), &[0]);
        a.reset();
        assert!(!a.has_colour_page());
        assert_eq!(a.colour_page_bytes(), 0);
    }

    /// Parts 2 and 3. The first emoji opens the page, the picture lands in the colour
    /// store rather than the coverage sheet, and the index carries [`COLOUR_BIT`].
    #[test]
    fn the_first_emoji_opens_the_colour_page_and_nothing_before_it_does() {
        let mut a = atlas();
        a.warm_buckets(" abc".chars(), &[0]);
        let coverage_before = a.rasterized();
        assert!(!a.has_colour_page());

        if colour_face(&mut a, '🔥').is_none() {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        }
        let index = a.index_for('🔥', Style::Regular, 0);
        assert_ne!(index, BLANK_INDEX, "the emoji resolved to nothing");
        assert_ne!(index & COLOUR_BIT, 0, "the index is not flagged as colour");
        assert!(a.has_colour_page(), "the emoji did not open the colour page");
        assert_eq!(a.colour_pictures(), 1);
        assert_eq!(
            a.colour_page_bytes(),
            (COLOUR_PAGE_SIZE as usize).pow(2) * 4
        );

        // The coverage sheet got the table row and none of the pixels.
        let uploads = a.take_colour_uploads();
        assert_eq!(uploads.len(), 1, "the picture did not reach the colour store");
        assert_eq!(uploads[0].pixels.len() as u32, uploads[0].width * uploads[0].height * 4);
        assert!(
            a.entries()[(index & !COLOUR_BIT) as usize].size[0] > 0.0,
            "the colour entry has no quad"
        );
        assert_eq!(
            a.rasterized() - coverage_before,
            1,
            "one picture, and it is the emoji's"
        );
    }

    /// The picture is **colour**, which is the bug: today's silhouette is the same
    /// emoji's luminance. Chroma spread, not exact pixels, so an Apple Color Emoji
    /// version bump does not redden it.
    #[test]
    fn the_emoji_picture_carries_chroma_rather_than_luminance() {
        let mut a = atlas();
        if colour_face(&mut a, '🔥').is_none() {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        }
        a.index_for('🔥', Style::Regular, 0);
        let uploads = a.take_colour_uploads();
        let picture = &uploads[0].pixels;

        let mut opaque = 0u32;
        let mut chromatic = 0u32;
        for px in picture.chunks_exact(4) {
            if px[3] < 200 {
                continue;
            }
            opaque += 1;
            let (hi, lo) = (px[0].max(px[1]).max(px[2]), px[0].min(px[1]).min(px[2]));
            if hi - lo > 32 {
                chromatic += 1;
            }
        }
        assert!(opaque > 0, "the emoji rasterized to nothing opaque");
        assert!(
            chromatic * 4 > opaque,
            "only {chromatic} of {opaque} opaque pixels carry chroma — this is the \
             DeviceGray silhouette the row was filed for"
        );
        assert!(
            picture.chunks_exact(4).all(|px| px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]),
            "not premultiplied: a channel exceeds its own alpha"
        );
    }

    /// Lever 2, as a count. Three buckets asked for, one picture stored — the coverage
    /// atlas would have stored three.
    #[test]
    fn three_subpixel_buckets_of_one_emoji_cost_one_colour_picture() {
        let mut a = atlas();
        if colour_face(&mut a, '🔥').is_none() {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        }
        let indices: Vec<u32> = (0..SUBPIXEL_BUCKETS)
            .map(|b| a.index_for('🔥', Style::Regular, b))
            .collect();
        assert_eq!(a.colour_pictures(), 1, "one bucket, not {SUBPIXEL_BUCKETS}");
        assert!(
            indices.windows(2).all(|w| w[0] == w[1]),
            "the three buckets took three table rows: {indices:?}"
        );

        // The control: the same three buckets of a letter still cost three pictures, so
        // the collapse is the colour path's and not a change to the coverage atlas.
        let letter: Vec<u32> = (0..SUBPIXEL_BUCKETS)
            .map(|b| a.index_for('m', Style::Regular, b))
            .collect();
        assert_eq!(
            letter.iter().collect::<std::collections::HashSet<_>>().len(),
            SUBPIXEL_BUCKETS as usize,
            "the coverage atlas lost its subpixel buckets: {letter:?}"
        );
    }

    /// The live path for a real stream. `mt-core` hands the atlas `🔥` carrying VS16 as
    /// a mark, so the cluster path has to reach the colour store too — a fix that only
    /// routed `index_for` would pass its own unit test and never fire in the app.
    #[test]
    fn an_emoji_carrying_a_variation_selector_reaches_the_colour_store() {
        let mut a = atlas();
        if colour_face(&mut a, '🔥').is_none() {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        }
        let marks = ['\u{FE0F}', '\0', '\0'];
        let index = a.index_for_cluster('🔥', &marks, Style::Regular, 0);
        assert_ne!(index, BLANK_INDEX);
        assert_ne!(
            index & COLOUR_BIT,
            0,
            "VS16 sent the emoji down the coverage path — this is what the app draws"
        );
        assert!(a.has_colour_page());

        // And a ZWJ sequence's base, which arrives the same shape.
        let zwj = ['\u{200D}', '\0', '\0'];
        let joined = a.index_for_cluster('👨', &zwj, Style::Regular, 0);
        assert_ne!(joined & COLOUR_BIT, 0, "a ZWJ base lost its colour");
    }

    /// A monochrome cluster is untouched by any of it: an accented letter still packs
    /// into the coverage sheet and opens no colour page.
    #[test]
    fn a_monochrome_cluster_still_takes_the_coverage_path() {
        let mut a = atlas();
        let marks = ['\u{0301}', '\0', '\0'];
        let index = a.index_for_cluster('e', &marks, Style::Regular, 1);
        assert_ne!(index, BLANK_INDEX);
        assert_eq!(index & COLOUR_BIT, 0, "a Latin cluster was flagged colour");
        assert!(!a.has_colour_page());
    }

    /// Part 5. The named face and the cascade agree, which is what makes naming it a
    /// determinism guarantee rather than a change of pixels — the cascade already found
    /// Apple Color Emoji, which is why `R9k-01`'s screenshot has Apple's silhouette.
    #[test]
    fn the_named_emoji_face_is_the_one_the_cascade_was_already_finding() {
        let mut a = atlas();
        let Some(cascaded) = colour_face(&mut a, '🔥') else {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        };
        let named = a
            .fonts_mut()
            .resolve_in_emoji_face('🔥')
            .expect("the named face has no fire emoji");
        assert_eq!(
            a.fonts().font(cascaded).family(),
            a.fonts().font(named.font).family(),
            "the named face and the cascade disagree; naming it changes pixels, not just \
             determinism"
        );
    }

    /// Below the emoji-presentation floor nothing moves. `→ ™ ⚠` keep whatever face the
    /// cascade gave them today, so no existing golden can move because of part 5.
    #[test]
    fn a_text_presentation_character_is_left_to_the_cascade() {
        let mut a = atlas();
        for c in ['→', '™', '⚠', '✓', '▶'] {
            let index = a.index_for(c, Style::Regular, 0);
            assert_eq!(
                index & COLOUR_BIT,
                0,
                "{c:?} was promoted to colour; it is text by default"
            );
        }
        assert!(!a.has_colour_page(), "text-presentation characters opened a colour page");
    }

    /// A variation selector is an explicit request for the colour spelling, and `⚠️` is
    /// how a real stream spells it. Without the promotion this stays the text family's
    /// monochrome glyph — correct for a bare `⚠`, wrong here.
    #[test]
    fn an_emoji_presentation_selector_promotes_a_text_character_to_colour() {
        let mut a = atlas();
        if colour_face(&mut a, '🔥').is_none() {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        }
        let marks = ['\u{FE0F}', '\0', '\0'];
        for c in ['⚠', '❤', '⭐'] {
            let plain = a.index_for(c, Style::Regular, 0);
            assert_eq!(plain & COLOUR_BIT, 0, "bare {c:?} must stay text");
            let promoted = a.index_for_cluster(c, &marks, Style::Regular, 0);
            assert_ne!(
                promoted & COLOUR_BIT,
                0,
                "{c:?} + VS16 did not reach the colour store"
            );
        }
    }

    /// A full colour page is not fatal, exactly as a full coverage sheet is not: the
    /// emoji draws blank and the counter says so.
    #[test]
    fn a_full_colour_page_reports_itself_instead_of_panicking() {
        let mut a = atlas().with_colour_size(16);
        if colour_face(&mut a, '🔥').is_none() {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        }
        // 16² cannot hold a single ~40 px emoji.
        let index = a.index_for('🔥', Style::Regular, 0);
        assert_eq!(index, BLANK_INDEX);
        assert_eq!(a.colour_pack_failures(), 1);
        assert_eq!(a.colour_pictures(), 0);
    }
}

/// The bytes `R9k-01` owes, counted rather than estimated — `capacity_question`'s method
/// applied to the colour store.
///
/// Counts, not timings: this session ran in a fan-out round and a frame time taken under
/// three concurrent builds reports their cost as its own (`REMEDIATION.md` §1.11).
#[cfg(test)]
mod colour_capacity_question {
    use super::*;

    const PT: f64 = 14.0;
    const SCALE: f64 = 2.0;

    /// A spread of what a real session actually shows: status ticks, reactions, the
    /// handful a prompt theme paints. Tens of distinct emoji, which is the demand the
    /// page is sized to.
    /// **Single codepoints only, all emoji-presentation by default.** A text-presentation
    /// character promoted by VS16 — `⚠️` is `U+26A0 U+FE0F` — is two `char`s and takes the
    /// cluster path, so putting one here would count its base as a coverage picture and
    /// make this sweep measure two things at once. `an_emoji_presentation_selector_…`
    /// covers that spelling.
    const EMOJI: &str = "🔥✅❌🎉🚀💡🐛📦🔒🌟👍👎🧠🎯🔧📝🟢🔴🟡🔵🟩🥇🍎🌈🦀\
                         😀😅😂🤔😎😴🙏👀💻📈📉🔍🧪🧵🪝🧩🎨📁";

    fn grid_atlas() -> Atlas {
        Atlas::new(FontSet::new(PT, SCALE).expect("no usable monospace font"))
    }

    /// What one colour page holds, what it costs, and what each of the row's three levers
    /// is worth in bytes.
    #[test]
    fn what_the_colour_store_costs_and_what_each_lever_saves() {
        let mut a = grid_atlas();
        if a.fonts_mut()
            .resolve('🔥', Style::Regular)
            .map(|r| r.font)
            .is_none_or(|f| !a.fonts().font(f).is_colour())
        {
            eprintln!("no colour emoji face on this machine; skipping");
            return;
        }

        // Every bucket asked for, exactly as the grid asks: the collapse is the store's.
        for c in EMOJI.chars() {
            for bucket in 0..SUBPIXEL_BUCKETS {
                a.index_for(c, Style::Regular, bucket);
            }
        }
        let uploads = a.take_colour_uploads();
        let distinct = uploads.len();
        assert!(distinct > 0, "no emoji rasterized");

        let px: usize = uploads
            .iter()
            .map(|u| (u.width as usize) * (u.height as usize))
            .sum();
        let (w_min, w_max) = (
            uploads.iter().map(|u| u.width).min().unwrap(),
            uploads.iter().map(|u| u.width).max().unwrap(),
        );
        let (h_min, h_max) = (
            uploads.iter().map(|u| u.height).min().unwrap(),
            uploads.iter().map(|u| u.height).max().unwrap(),
        );
        let mean_px = px / distinct;

        let page = a.colour_page_bytes();
        let page_px = (COLOUR_PAGE_SIZE as usize).pow(2);
        println!(
            "{PT} pt @ {SCALE}x · {distinct} distinct emoji · picture {w_min}..{w_max} × \
             {h_min}..{h_max} px · mean {mean_px} px = {} B each",
            mean_px * 4
        );
        println!(
            "  colour page {COLOUR_PAGE_SIZE}² RGBA = {} B ({:.2} MB) · {:.1}% packed · \
             {distinct} of ~{} pictures held",
            page,
            page as f64 / (1024.0 * 1024.0),
            (px as f64 / page_px as f64) * 100.0,
            page_px / mean_px,
        );

        // Lever 1 — lazy allocation. The whole page against a session that shows none.
        let quiet = grid_atlas();
        println!(
            "  lever 1 lazy allocation: a session with no emoji pays {} B; this one pays {page} B",
            quiet.colour_page_bytes()
        );
        assert_eq!(quiet.colour_page_bytes(), 0);

        // Lever 2 — one bucket, not three. Measured as the pictures avoided.
        println!(
            "  lever 2 one bucket: {} pictures stored for {} bucket-requests · \
             3 buckets would cost {} B of picture data against {} B",
            a.colour_pictures(),
            distinct * SUBPIXEL_BUCKETS as usize,
            px * 4 * SUBPIXEL_BUCKETS as usize,
            px * 4,
        );
        assert_eq!(a.colour_pictures() as usize, distinct);

        // Lever 3 — a page sized to emoji demand. The text sheet's dimensions in RGBA.
        let mirrored = (ATLAS_SIZE as usize).pow(2) * 4;
        println!(
            "  lever 3 page sized to demand: {COLOUR_PAGE_SIZE}² = {} B against \
             {ATLAS_SIZE}² RGBA = {} B ({:.0} MB), a {}× saving",
            page,
            mirrored,
            mirrored as f64 / (1024.0 * 1024.0),
            mirrored / page,
        );

        // The page has to hold a real session's demand with room over, or lever 3 has
        // been taken too far and emoji start drawing blank.
        assert_eq!(
            a.colour_pack_failures(),
            0,
            "{distinct} distinct emoji already fill a {COLOUR_PAGE_SIZE}² page"
        );
        assert!(
            px * 3 < page_px,
            "a real session's emoji already use a third of the page — size it up"
        );
    }

    /// The control the acceptance property rests on: the coverage atlas's numbers with a
    /// colour page open beside it are the numbers it has without one.
    #[test]
    fn the_coverage_atlas_does_not_move_when_a_colour_page_opens() {
        let latin: Vec<char> = (' '..='~').collect();

        let mut without = grid_atlas();
        without.warm_buckets(latin.iter().copied(), &[0, 1, 2]);

        let mut with = grid_atlas();
        with.warm_buckets(latin.iter().copied(), &[0, 1, 2]);
        for c in EMOJI.chars() {
            with.index_for(c, Style::Regular, 0);
        }

        let coverage_pictures = |a: &Atlas| a.entries().len() - 1 - a.colour_pictures() as usize;
        println!(
            "coverage atlas · no emoji: {} pictures, {:.1}% packed · with {} emoji: {} \
             pictures, {:.1}% packed",
            coverage_pictures(&without),
            without.occupancy() * 100.0,
            with.colour_pictures(),
            coverage_pictures(&with),
            with.occupancy() * 100.0,
        );
        assert_eq!(
            coverage_pictures(&without),
            coverage_pictures(&with),
            "an emoji added a picture to the coverage sheet"
        );
        assert!(
            (without.occupancy() - with.occupancy()).abs() < f32::EPSILON,
            "the coverage sheet's packed area moved: {} vs {}",
            without.occupancy(),
            with.occupancy()
        );
        assert_eq!(without.colour_page_bytes(), 0);
        assert_eq!(
            with.colour_page_bytes(),
            (COLOUR_PAGE_SIZE as usize).pow(2) * 4
        );
    }
}

