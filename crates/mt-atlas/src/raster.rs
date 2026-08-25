//! Single-glyph rasterization into 8-bit coverage.
//!
//! Grayscale AA with LCD font smoothing **off**, by design. We correct the gamma
//! ourselves in the fragment shader, which is why the text stays consistent across
//! backgrounds. Turning smoothing on here would bake the background assumption into
//! the atlas.
//!
//! Everything in this module is in **device pixels**. Points appear only in the layout
//! maths on the way in.

use core_foundation::attributed_string::CFMutableAttributedString;
use core_foundation::base::{CFRange, TCFType};
use core_foundation::string::CFString;
use core_graphics::base::CGGlyph;
use core_graphics::color_space::CGColorSpace;
use core_graphics::context::CGContext;
use core_graphics::geometry::CGPoint;
use core_text::font::CTFont;
use core_text::font_descriptor::kCTFontDefaultOrientation;
use core_text::line::CTLine;
use core_text::string_attributes::kCTFontAttributeName;

use crate::font::Font;

/// Horizontal subpixel variants — the design's "Subpixel positioning".
///
/// A monospace advance is fractional, so column *n* lands on a fractional device pixel.
/// Three variants at 0, 1/3, 2/3 of a pixel cover that. Vertical position is always
/// integral because baselines are snapped to the pixel grid, so there are no vertical
/// variants.
pub const SUBPIXEL_BUCKETS: u8 = 3;

/// One texel of padding on every side, so linear sampling at the quad edge never
/// bleeds in a neighbouring glyph.
const PAD: i32 = 1;
/// CoreText's typographic bounds can stop one antialiased pixel short above CJK ink
/// (observed with Menlo's CJK fallback at 12 pt, 1x). Keep one extra row only at the
/// top; widening every edge would spend atlas capacity without fixing another boundary.
const EXTRA_TOP_PAD: i32 = 1;

/// A rasterized glyph: coverage bytes plus where the quad sits relative to the pen.
pub struct RasterGlyph {
    /// Coverage, row-major, `width * height` bytes, top row first.
    pub coverage: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Quad left edge, device pixels right of the pen origin. Often negative.
    pub left: i32,
    /// Quad top edge, device pixels **below** the baseline. Negative for anything with
    /// ink above the baseline, which is nearly everything.
    pub top: i32,
}

impl RasterGlyph {
    /// Drops the speculative second top guard when CoreText left both guard rows empty.
    /// Most Latin glyphs take this path, so the CJK clipping repair does not consume
    /// atlas height for every picture.
    fn trim_spare_top_guard(mut self) -> Self {
        let stride = self.width as usize;
        if self.height > 2
            && self.coverage[..stride].iter().all(|&alpha| alpha == 0)
            && self.coverage[stride..stride * 2]
                .iter()
                .all(|&alpha| alpha == 0)
        {
            self.coverage.copy_within(stride.., 0);
            self.coverage.truncate(self.coverage.len() - stride);
            self.height -= 1;
            self.top += 1;
        }
        self
    }
}

impl RasterGlyph {
    pub fn is_blank(&self) -> bool {
        self.coverage.iter().all(|&c| c == 0)
    }

    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        self.coverage[(y * self.width + x) as usize]
    }
}

/// A rasterized **colour** glyph: premultiplied RGBA, four bytes per pixel.
///
/// Deliberately not a widened [`RasterGlyph`]. That type's `coverage_at` indexes
/// `y * width + x` and every caller of it assumes one byte per pixel; widening it would
/// cost the coverage path a multiply per tap to fix a face nothing but emoji uses.
pub struct ColourGlyph {
    /// Premultiplied RGBA, row-major, `width * height * 4` bytes, top row first.
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Quad left edge, device pixels right of the pen origin.
    pub left: i32,
    /// Quad top edge, device pixels below the baseline.
    pub top: i32,
}

impl ColourGlyph {
    /// Blank means every pixel fully transparent — the alpha channel, not the colour.
    pub fn is_blank(&self) -> bool {
        self.pixels.chunks_exact(4).all(|px| px[3] == 0)
    }

    /// Centres the padded colour quad in a primary terminal cell.
    ///
    /// Text fallbacks share the primary baseline. Emoji are pictures rather than
    /// baseline-bearing text, and Ghostty centres them vertically after constraining
    /// their size. Keeping the transparent raster padding in the calculation places
    /// the actual ink one pixel inside each edge when the picture fills the row.
    pub(crate) fn centre_in_cell(&mut self, cell_height: f64, baseline: f64) {
        let top_in_cell = ((cell_height - f64::from(self.height)) / 2.0).round();
        self.top = (top_in_cell - baseline).round() as i32;
    }

    fn trim_spare_top_guard(mut self) -> Self {
        let stride = self.width as usize * 4;
        let row_clear = |row: &[u8]| row.chunks_exact(4).all(|pixel| pixel[3] == 0);
        if self.height > 2
            && row_clear(&self.pixels[..stride])
            && row_clear(&self.pixels[stride..stride * 2])
        {
            self.pixels.copy_within(stride.., 0);
            self.pixels.truncate(self.pixels.len() - stride);
            self.height -= 1;
            self.top += 1;
        }
        self
    }
}

/// The padded device-pixel box a set of parts occupies, shared by both rasterizers.
struct GlyphBox {
    left: i32,
    bottom: i32,
    top: i32,
    width: u32,
    height: u32,
    scale: f64,
}

pub struct Rasterizer {
    gray: CGColorSpace,
    /// Opened on the first colour glyph and never before: a session that draws no emoji
    /// pays nothing for this field but the `Option`'s discriminant.
    srgb: std::cell::OnceCell<CGColorSpace>,
}

impl Default for Rasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Rasterizer {
    pub fn new() -> Self {
        Self {
            gray: CGColorSpace::create_device_gray(),
            srgb: std::cell::OnceCell::new(),
        }
    }

    /// Rasterizes one glyph at one subpixel bucket.
    ///
    /// Returns `None` for a glyph with no ink — a space, for example. Blank cells emit
    /// no instance at all, so there is nothing to store.
    pub fn rasterize(&self, font: &Font, glyph: u16, bucket: u8) -> Option<RasterGlyph> {
        self.rasterize_cluster(&[(font, glyph)], bucket)
    }

    /// Rasterizes a base glyph with its combining marks stacked on it, as one picture.
    ///
    /// All parts are drawn at the **same pen position**. That is the correct placement,
    /// not an approximation: a combining mark has zero advance and its outline is
    /// designed against the base's origin, so stacking at one pen is what the font
    /// intends. It also means marks need no shaping pass and no layout engine.
    ///
    /// One picture rather than a second instance per mark, because the instance buffer
    /// is indexed `row * cols + col` — there is no second slot at a cell's index to put
    /// an overlay in.
    ///
    /// Parts may come from different fonts: an accent absent from the primary family
    /// resolves through the cascade like any other character.
    pub fn rasterize_cluster(&self, parts: &[(&Font, u16)], bucket: u8) -> Option<RasterGlyph> {
        let subpixel = f64::from(bucket % SUBPIXEL_BUCKETS) / f64::from(SUBPIXEL_BUCKETS);
        let GlyphBox {
            left,
            bottom,
            top,
            width,
            height,
            scale,
        } = Self::glyph_box(parts)?;

        // DeviceGray with no alpha channel: white ink on black, read back as coverage.
        // `kCGImageAlphaOnly` would be the direct equivalent, but the Rust binding
        // requires a colour space and CoreGraphics wants NULL for that combination.
        let mut ctx = CGContext::create_bitmap_context(
            None,
            width as usize,
            height as usize,
            8,
            width as usize,
            &self.gray,
            core_graphics::base::kCGImageAlphaNone,
        );

        ctx.set_should_antialias(true);
        ctx.set_allows_antialiasing(true);
        // Grayscale AA, not LCD subpixel — see the module comment.
        ctx.set_should_smooth_fonts(false);
        ctx.set_allows_font_smoothing(false);
        // We place the glyph at an exact subpixel offset ourselves; CoreGraphics must
        // not quantize it back to a whole pixel.
        ctx.set_allows_font_subpixel_positioning(true);
        ctx.set_should_subpixel_position_fonts(true);
        ctx.set_allows_font_subpixel_quantization(false);
        ctx.set_should_subpixel_quantize_fonts(false);

        ctx.set_gray_fill_color(1.0, 1.0);

        // The bitmap is device pixels; scaling the CTM lets the glyph be positioned in
        // points, which is what CoreText expects.
        ctx.scale(scale, scale);
        let position = CGPoint::new(
            (f64::from(-left) + subpixel) / scale,
            f64::from(-bottom) / scale,
        );
        // One call per distinct font; the shared pen is what stacks the marks.
        for &(font, glyph) in parts {
            font.ct().draw_glyphs(&[glyph], &[position], ctx.clone());
        }

        // A CGBitmapContext stores row 0 at the *top* of the image even though its
        // drawing origin is bottom-left, so the buffer is already in the atlas's
        // top-down order. Flipping here would invert every glyph.
        let stride = width as usize;
        let coverage = ctx.data()[..stride * height as usize].to_vec();

        Some(
            RasterGlyph {
                coverage,
                width,
                height,
                left,
                // `top` is measured up from the baseline; the grid's y runs down.
                top: -top,
            }
            .trim_spare_top_guard(),
        )
    }

    /// The union of every part's box, padded, in device pixels.
    ///
    /// Shared by both rasterizers so the colour path cannot drift from the coverage
    /// path's geometry — a colour quad that sized itself differently would sit at a
    /// different place in the cell than the same character's monochrome fallback.
    fn glyph_box(parts: &[(&Font, u16)]) -> Option<GlyphBox> {
        let (first_font, _) = *parts.first()?;
        let scale = first_font.scale();

        // A mark can reach above or beside the base.
        let (mut min_x, mut min_y) = (f64::MAX, f64::MAX);
        let (mut max_x, mut max_y) = (f64::MIN, f64::MIN);
        for &(font, glyph) in parts {
            let rect = font.bounding_rect(glyph);
            if !rect.size.width.is_finite() || !rect.size.height.is_finite() {
                return None;
            }
            min_x = min_x.min(rect.origin.x);
            min_y = min_y.min(rect.origin.y);
            max_x = max_x.max(rect.origin.x + rect.size.width);
            max_y = max_y.max(rect.origin.y + rect.size.height);
        }

        // The right edge gets an extra pixel because the subpixel shift moves ink
        // rightwards by up to 2/3 px.
        let left = (min_x * scale).floor() as i32 - PAD;
        let right = (max_x * scale).ceil() as i32 + PAD + 1;
        let bottom = (min_y * scale).floor() as i32 - PAD;
        let top = (max_y * scale).ceil() as i32 + PAD + EXTRA_TOP_PAD;

        let width = (right - left) as u32;
        let height = (top - bottom) as u32;
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return None;
        }
        Some(GlyphBox {
            left,
            bottom,
            top,
            width,
            height,
            scale,
        })
    }

    /// Rasterizes a grapheme cluster as **one shaped glyph**, into coverage.
    ///
    /// The text sibling of [`Self::rasterize_colour_shaped`]; see [`Self::shape`] for why
    /// this cannot be [`Self::rasterize_cluster`] with more parts.
    pub fn rasterize_shaped(&self, font: &Font, text: &[char], bucket: u8) -> Option<RasterGlyph> {
        let subpixel = f64::from(bucket % SUBPIXEL_BUCKETS) / f64::from(SUBPIXEL_BUCKETS);
        let (shaped, ct) = Self::shape(font, text)?;
        let GlyphBox {
            left,
            bottom,
            top,
            width,
            height,
            scale,
        } = Self::shaped_box(font, &shaped, &ct)?;

        let mut ctx = CGContext::create_bitmap_context(
            None,
            width as usize,
            height as usize,
            8,
            width as usize,
            &self.gray,
            core_graphics::base::kCGImageAlphaNone,
        );
        ctx.set_should_antialias(true);
        ctx.set_allows_antialiasing(true);
        ctx.set_should_smooth_fonts(false);
        ctx.set_allows_font_smoothing(false);
        ctx.set_allows_font_subpixel_positioning(true);
        ctx.set_should_subpixel_position_fonts(true);
        ctx.set_allows_font_subpixel_quantization(false);
        ctx.set_should_subpixel_quantize_fonts(false);
        ctx.set_gray_fill_color(1.0, 1.0);
        ctx.scale(scale, scale);

        // Each glyph at the pen the shaper chose, offset by the box origin — the one
        // difference from the stacking path, which puts every part at the same point.
        let origin = (
            (f64::from(-left) + subpixel) / scale,
            f64::from(-bottom) / scale,
        );
        for (glyph, at) in &shaped {
            let position = CGPoint::new(origin.0 + at.x, origin.1 + at.y);
            ct.draw_glyphs(&[*glyph], &[position], ctx.clone());
        }

        let stride = width as usize;
        let coverage = ctx.data()[..stride * height as usize].to_vec();
        Some(
            RasterGlyph {
                coverage,
                width,
                height,
                left,
                top: -top,
            }
            .trim_spare_top_guard(),
        )
    }

    /// Rasterizes a grapheme cluster as **one shaped glyph**, into premultiplied RGBA.
    ///
    /// The live path for every emoji family: a ZWJ sequence, a flag and a skin-tone
    /// modifier all resolve into the colour face, and `R9k`'s colour store takes them
    /// through the same detection a single colour glyph uses — the base decides the store.
    pub fn rasterize_colour_shaped(&self, font: &Font, text: &[char]) -> Option<ColourGlyph> {
        let (shaped, ct) = Self::shape(font, text)?;
        let GlyphBox {
            left,
            bottom,
            top,
            width,
            height,
            scale,
        } = Self::shaped_box(font, &shaped, &ct)?;

        let srgb = self.srgb.get_or_init(|| {
            CGColorSpace::create_with_name(unsafe { core_graphics::color_space::kCGColorSpaceSRGB })
                .unwrap_or_else(CGColorSpace::create_device_rgb)
        });
        let stride = width as usize * 4;
        let mut ctx = CGContext::create_bitmap_context(
            None,
            width as usize,
            height as usize,
            8,
            stride,
            srgb,
            core_graphics::base::kCGImageAlphaPremultipliedLast,
        );
        ctx.set_should_antialias(true);
        ctx.set_allows_antialiasing(true);
        ctx.set_should_smooth_fonts(false);
        ctx.set_allows_font_smoothing(false);
        ctx.scale(scale, scale);

        let origin = (f64::from(-left) / scale, f64::from(-bottom) / scale);
        for (glyph, at) in &shaped {
            let position = CGPoint::new(origin.0 + at.x, origin.1 + at.y);
            ct.draw_glyphs(&[*glyph], &[position], ctx.clone());
        }

        debug_assert_eq!(
            ctx.bytes_per_row(),
            stride,
            "CoreGraphics padded the shaped colour bitmap's rows"
        );
        let pixels = ctx.data()[..stride * height as usize].to_vec();
        Some(
            ColourGlyph {
                pixels,
                width,
                height,
                left,
                top: -top,
            }
            .trim_spare_top_guard(),
        )
    }

    /// Lays a grapheme cluster out with CoreText and returns the shaped run's glyphs and pen
    /// offsets, plus the union of their bounding boxes.
    ///
    /// **This is the call `index_for_cluster` could not be widened into, and the difference
    /// is shaping.** That path resolves each part separately and draws them all at one pen
    /// origin, which is exactly right for a combining mark — zero advance, outline designed
    /// against the base — and exactly wrong for an emoji family, whose parts are separate
    /// spacing characters that the font's own `GSUB` ligature turns into a single glyph.
    /// Handed 👨‍👩‍👧‍👦 as seven parts, the stacking path draws four people and three joiners on
    /// top of each other. `CTLine` runs the substitution, so the same sequence comes back as
    /// **one glyph** — the font's own — at one position.
    ///
    /// Runs **once per distinct cluster**, behind the atlas's cache, never per frame.
    fn shape(font: &Font, text: &[char]) -> Option<(Vec<(CGGlyph, CGPoint)>, CTFont)> {
        let string: String = text.iter().collect();
        let mut attributed = CFMutableAttributedString::new();
        attributed.replace_str(&CFString::new(&string), CFRange::init(0, 0));
        let full = CFRange::init(0, attributed.char_len());
        unsafe {
            attributed.set_attribute(full, kCTFontAttributeName, font.ct());
        }
        let line = CTLine::new_with_attributed_string(attributed.as_concrete_TypeRef());

        // One run per font CoreText chose. A cascade inside the cluster is normal — the
        // base can come from the emoji face and a stray part from the text family — so the
        // glyphs are collected per run and each run keeps the font it was shaped in.
        let mut out: Vec<(CGGlyph, CGPoint)> = Vec::new();
        let mut run_font: Option<CTFont> = None;
        for run in line.glyph_runs().iter() {
            let glyphs = run.glyphs();
            let positions = run.positions();
            if run_font.is_none() {
                run_font = run.attributes().and_then(|attrs| {
                    attrs
                        .find(unsafe { CFString::wrap_under_get_rule(kCTFontAttributeName) })
                        .map(|f| unsafe { CTFont::wrap_under_get_rule(f.as_CFTypeRef().cast()) })
                });
            }
            for (&glyph, &position) in glyphs.iter().zip(positions.iter()) {
                out.push((glyph, position));
            }
        }
        if out.is_empty() {
            return None;
        }
        Some((out, run_font.unwrap_or_else(|| font.ct().clone())))
    }

    /// The device-pixel box a shaped run occupies, padded like every other glyph's.
    fn shaped_box(font: &Font, shaped: &[(CGGlyph, CGPoint)], ct: &CTFont) -> Option<GlyphBox> {
        let scale = font.scale();
        let (mut min_x, mut min_y) = (f64::MAX, f64::MAX);
        let (mut max_x, mut max_y) = (f64::MIN, f64::MIN);
        for &(glyph, at) in shaped {
            let rect = ct.get_bounding_rects_for_glyphs(kCTFontDefaultOrientation, &[glyph]);
            if !rect.size.width.is_finite() || !rect.size.height.is_finite() {
                return None;
            }
            min_x = min_x.min(rect.origin.x + at.x);
            min_y = min_y.min(rect.origin.y + at.y);
            max_x = max_x.max(rect.origin.x + at.x + rect.size.width);
            max_y = max_y.max(rect.origin.y + at.y + rect.size.height);
        }
        let left = (min_x * scale).floor() as i32 - PAD;
        let right = (max_x * scale).ceil() as i32 + PAD + 1;
        let bottom = (min_y * scale).floor() as i32 - PAD;
        let top = (max_y * scale).ceil() as i32 + PAD + EXTRA_TOP_PAD;
        let (width, height) = ((right - left) as u32, (top - bottom) as u32);
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return None;
        }
        Some(GlyphBox {
            left,
            bottom,
            top,
            width,
            height,
            scale,
        })
    }

    /// Rasterizes one glyph from a **colour** face into premultiplied RGBA.
    ///
    /// No subpixel bucket, and that is a decision rather than an omission: an emoji is
    /// not text ink. Subpixel positioning exists so stems align across a column of
    /// letters, and nobody reads a fire emoji for stem alignment — so the colour store
    /// keeps one variant per glyph where the coverage atlas keeps three.
    pub fn rasterize_colour(&self, font: &Font, glyph: u16) -> Option<ColourGlyph> {
        self.rasterize_colour_cluster(&[(font, glyph)])
    }

    /// The colour equivalent of [`Self::rasterize_cluster`]: every part at one pen.
    ///
    /// A VS16 or a ZWJ arrives here as a mark on the base, so this is the path a real
    /// `🔥\u{FE0F}` takes — the bare codepoint is the rarer form.
    pub fn rasterize_colour_cluster(&self, parts: &[(&Font, u16)]) -> Option<ColourGlyph> {
        let GlyphBox {
            left,
            bottom,
            top,
            width,
            height,
            scale,
        } = Self::glyph_box(parts)?;

        // sRGB rather than DeviceRGB: the texture is sampled as `_srgb`, so the hardware
        // undoes exactly this transfer function on the way in and the emoji lands in the
        // same linear space the text colours are converted to per vertex.
        let srgb = self.srgb.get_or_init(|| {
            CGColorSpace::create_with_name(unsafe { core_graphics::color_space::kCGColorSpaceSRGB })
                .unwrap_or_else(CGColorSpace::create_device_rgb)
        });

        // Premultiplied, byte order R,G,B,A — what `RGBA8Unorm_sRGB` expects. The
        // premultiply happens in sRGB space, which is exact wherever alpha is 1 and that
        // is nearly every pixel of an emoji; only the antialiased rim approximates.
        let stride = width as usize * 4;
        let mut ctx = CGContext::create_bitmap_context(
            None,
            width as usize,
            height as usize,
            8,
            stride,
            srgb,
            core_graphics::base::kCGImageAlphaPremultipliedLast,
        );

        ctx.set_should_antialias(true);
        ctx.set_allows_antialiasing(true);
        ctx.set_should_smooth_fonts(false);
        ctx.set_allows_font_smoothing(false);

        ctx.scale(scale, scale);
        let position = CGPoint::new(f64::from(-left) / scale, f64::from(-bottom) / scale);
        for &(font, glyph) in parts {
            font.ct().draw_glyphs(&[glyph], &[position], ctx.clone());
        }

        // Same top-down order as the coverage path — see `rasterize_cluster`. The stride
        // is asserted rather than assumed: CoreGraphics may pad a row, and a padded row
        // read as tight shears the picture one pixel further left on every scanline.
        debug_assert_eq!(
            ctx.bytes_per_row(),
            stride,
            "CoreGraphics padded the colour bitmap's rows"
        );
        let pixels = ctx.data()[..stride * height as usize].to_vec();

        Some(
            ColourGlyph {
                pixels,
                width,
                height,
                left,
                top: -top,
            }
            .trim_spare_top_guard(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font() -> Font {
        Font::new(15.0, 2.0).expect("no usable monospace font")
    }

    /// Runs `body` against the colour face, or reports the machine has none and skips.
    /// `Font` is not `Clone` — it owns a `CTFont` — so the set stays alive around the call.
    fn with_emoji_font(body: impl FnOnce(&Font)) -> bool {
        let Ok(mut set) = crate::FontSet::new(15.0, 2.0) else {
            return false;
        };
        let Some(resolved) = set.resolve_in_emoji_face('\u{1F600}') else {
            return false;
        };
        body(set.font(resolved.font));
        true
    }

    /// **`R7-02d-02`'s acceptance, measured where the claim actually lives.**
    ///
    /// "One shaped glyph, the font's own ligature" is a statement about `GSUB`, and this is
    /// the direct reading of it: shaping a family emoji's **seven** scalars returns **one**
    /// glyph. The stacking path cannot produce that number — `index_for_cluster` resolves
    /// each part separately and would hand the rasterizer seven, drawn at one pen origin,
    /// which is the "four people and three joiners on top of each other" `R7-02d` measured.
    ///
    /// Pixel forensics would be a weaker witness for the same fact: a stacked family and a
    /// ligated one both have ink in the same cell, and telling them apart by chroma depends
    /// on which font version is installed. A glyph count does not.
    #[test]
    fn a_family_emoji_shapes_to_the_fonts_own_single_glyph() {
        let ran = with_emoji_font(|f| {
            let family: Vec<char> = "👨\u{200D}👩\u{200D}👧\u{200D}👦".chars().collect();
            assert_eq!(family.len(), 7, "the corpus is the seven-scalar spelling");
            let (shaped, _) = Rasterizer::shape(f, &family).expect("the family must shape");
            assert_eq!(
                shaped.len(),
                1,
                "seven scalars came back as {} glyphs — the ligature did not run, which is the \
             stacking path's picture with a shaping call in front of it",
                shaped.len()
            );

            // The other two families in the row, on the same reading.
            let flag: Vec<char> = "🇺🇸".chars().collect();
            assert_eq!(flag.len(), 2);
            let (shaped, _) = Rasterizer::shape(f, &flag).expect("the flag must shape");
            assert_eq!(
                shaped.len(),
                1,
                "two regional indicators are one flag glyph"
            );

            let tone: Vec<char> = "👍\u{1F3FD}".chars().collect();
            let (shaped, _) = Rasterizer::shape(f, &tone).expect("the modifier must shape");
            assert_eq!(
                shaped.len(),
                1,
                "base plus skin tone is one glyph, not a swatch on top"
            );
        });
        if !ran {
            eprintln!("no colour emoji face on this machine; skipping");
        }
    }

    /// And the shaped picture has ink, in colour, at a sane size — the glyph count above
    /// says the ligature ran, this says the result is drawable.
    #[test]
    fn a_shaped_family_rasterises_to_a_colour_picture() {
        let ran = with_emoji_font(|f| {
            let family: Vec<char> = "👨\u{200D}👩\u{200D}👧\u{200D}👦".chars().collect();
            let g = Rasterizer::new()
                .rasterize_colour_shaped(f, &family)
                .expect("the family must rasterise");
            assert!(!g.is_blank(), "the shaped family drew nothing");
            assert!(g.width > 0 && g.height > 0 && g.width < 4096);
            // Chromatic, on the same measure `R9k`'s golden uses: a monochrome silhouette has
            // r == g == b at every pixel.
            let spread = g
                .pixels
                .chunks_exact(4)
                .filter(|px| px[3] > 0)
                .map(|px| {
                    let hi = i32::from(*px[..3].iter().max().unwrap());
                    let lo = i32::from(*px[..3].iter().min().unwrap());
                    hi - lo
                })
                .max()
                .unwrap_or(0);
            assert!(
                spread > 40,
                "the shaped family came back monochrome, spread {spread}"
            );
        });
        if !ran {
            eprintln!("no colour emoji face on this machine; skipping");
        }
    }

    #[test]
    fn a_letter_rasterizes_with_ink() {
        let f = font();
        let g = f.glyph('M').unwrap();
        let r = Rasterizer::new()
            .rasterize(&f, g, 0)
            .expect("M must raster");
        assert!(r.width > 0 && r.height > 0);
        assert!(!r.is_blank(), "M produced no coverage");
        assert!(
            r.coverage.iter().any(|&c| c > 200),
            "M has no near-opaque texels; antialiasing or fill colour is wrong"
        );
    }

    #[test]
    fn a_space_has_no_ink() {
        let f = font();
        let g = f.glyph(' ').unwrap();
        match Rasterizer::new().rasterize(&f, g, 0) {
            None => {}
            Some(r) => assert!(r.is_blank(), "space produced coverage"),
        }
    }

    #[test]
    fn coverage_is_top_down() {
        // The bitmap is cropped to the glyph's own bounding box, so a glyph that simply
        // "sits high in the cell" proves nothing — its ink fills its box either way.
        // 'T' and 'L' are decisive because each is lopsided *within* its own box, in
        // opposite directions: T is a full-width bar over a narrow stem, L the reverse.
        let f = font();
        let r = Rasterizer::new();

        let bias = |c: char| {
            let g = r.rasterize(&f, f.glyph(c).unwrap(), 0).unwrap();
            let row_ink = |y: u32| {
                (0..g.width)
                    .map(|x| u32::from(g.coverage_at(x, y)))
                    .sum::<u32>()
            };
            let top: u32 = (0..g.height / 2).map(row_ink).sum();
            let bottom: u32 = (g.height / 2..g.height).map(row_ink).sum();
            (top, bottom)
        };

        let (t_top, t_bottom) = bias('T');
        assert!(
            t_top > t_bottom,
            "'T' is bottom-heavy ({t_top} vs {t_bottom}) — rows are flipped"
        );

        let (l_top, l_bottom) = bias('L');
        assert!(
            l_bottom > l_top,
            "'L' is top-heavy ({l_top} vs {l_bottom}) — rows are flipped"
        );
    }

    #[test]
    fn the_quad_sits_above_the_baseline_for_uppercase() {
        let f = font();
        let r = Rasterizer::new()
            .rasterize(&f, f.glyph('M').unwrap(), 0)
            .unwrap();
        // `top` is y-down from the baseline, so ink above the baseline is negative.
        assert!(
            r.top < 0,
            "M's quad top is at {}, expected above the baseline",
            r.top
        );
        assert!(
            r.top + r.height as i32 <= PAD + 1,
            "M extends {} px below the baseline",
            r.top + r.height as i32
        );
    }

    #[test]
    fn a_descender_reaches_below_the_baseline() {
        let f = font();
        let rasterizer = Rasterizer::new();
        let m = rasterizer.rasterize(&f, f.glyph('M').unwrap(), 0).unwrap();
        let g = rasterizer.rasterize(&f, f.glyph('g').unwrap(), 0).unwrap();
        assert!(
            g.top + g.height as i32 > m.top + m.height as i32,
            "'g' does not descend below 'M'"
        );
    }

    #[test]
    fn subpixel_buckets_produce_different_rasterizations() {
        let f = font();
        let r = Rasterizer::new();
        let g = f.glyph('l').unwrap();
        let a = r.rasterize(&f, g, 0).unwrap();
        let c = r.rasterize(&f, g, 2).unwrap();
        assert_eq!(
            (a.width, a.height),
            (c.width, c.height),
            "same box expected"
        );
        assert_ne!(
            a.coverage, c.coverage,
            "bucket 0 and bucket 2 are identical — subpixel positioning is being quantized away"
        );
    }

    /// A combining mark must add ink to the base without displacing it — that is the
    /// difference between "é" and "e" followed by a stray accent in the next column.
    #[test]
    fn a_cluster_stacks_its_mark_onto_the_base() {
        let f = font();
        let r = Rasterizer::new();
        let e = f.glyph('e').unwrap();
        let Some(acute) = f.glyph('\u{0301}') else {
            eprintln!("font has no combining acute; skipping");
            return;
        };

        let plain = r.rasterize(&f, e, 0).unwrap();
        let cluster = r.rasterize_cluster(&[(&f, e), (&f, acute)], 0).unwrap();

        let ink = |g: &RasterGlyph| g.coverage.iter().map(|&c| u64::from(c)).sum::<u64>();
        assert!(
            ink(&cluster) > ink(&plain),
            "the accent contributed no ink: {} vs {}",
            ink(&cluster),
            ink(&plain)
        );
        assert!(
            cluster.top <= plain.top,
            "the accent sits above the base, so the cluster box must start higher"
        );
    }

    #[test]
    fn a_cluster_of_one_matches_a_plain_glyph() {
        let f = font();
        let r = Rasterizer::new();
        let g = f.glyph('M').unwrap();
        let single = r.rasterize(&f, g, 1).unwrap();
        let cluster = r.rasterize_cluster(&[(&f, g)], 1).unwrap();
        assert_eq!(
            (single.width, single.height),
            (cluster.width, cluster.height)
        );
        assert_eq!(single.coverage, cluster.coverage);
    }

    #[test]
    fn an_empty_cluster_rasterizes_to_nothing() {
        assert!(Rasterizer::new().rasterize_cluster(&[], 0).is_none());
    }

    #[test]
    fn buckets_shift_ink_rightwards() {
        // The centre of mass must move right as the bucket increases; that is the whole
        // point of the variants.
        let f = font();
        let r = Rasterizer::new();
        let g = f.glyph('l').unwrap();
        let centroid = |rg: &RasterGlyph| {
            let mut sum = 0.0f64;
            let mut weight = 0.0f64;
            for y in 0..rg.height {
                for x in 0..rg.width {
                    let c = f64::from(rg.coverage_at(x, y));
                    sum += c * f64::from(x);
                    weight += c;
                }
            }
            sum / weight
        };
        let c0 = centroid(&r.rasterize(&f, g, 0).unwrap());
        let c1 = centroid(&r.rasterize(&f, g, 1).unwrap());
        let c2 = centroid(&r.rasterize(&f, g, 2).unwrap());
        assert!(
            c0 < c1 && c1 < c2,
            "centroids not increasing: {c0} {c1} {c2}"
        );
        assert!(
            (c2 - c0) < 1.0,
            "bucket 2 shifted by {} px, expected under one pixel",
            c2 - c0
        );
    }
}
