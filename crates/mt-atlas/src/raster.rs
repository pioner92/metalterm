//! Single-glyph rasterization into 8-bit coverage.
//!
//! Grayscale AA with LCD font smoothing **off** (RENDERER §2). We correct the gamma
//! ourselves in the fragment shader, which is why the text stays consistent across
//! backgrounds. Turning smoothing on here would bake the background assumption into
//! the atlas.
//!
//! Everything in this module is in **device pixels**. Points appear only in the layout
//! maths on the way in.

use core_graphics::color_space::CGColorSpace;
use core_graphics::context::CGContext;
use core_graphics::geometry::CGPoint;

use crate::font::Font;

/// Horizontal subpixel variants (RENDERER §2, "Subpixel positioning").
///
/// A monospace advance is fractional, so column *n* lands on a fractional device pixel.
/// Three variants at 0, 1/3, 2/3 of a pixel cover that. Vertical position is always
/// integral because baselines are snapped to the pixel grid, so there are no vertical
/// variants.
pub const SUBPIXEL_BUCKETS: u8 = 3;

/// One texel of padding on every side, so linear sampling at the quad edge never
/// bleeds in a neighbouring glyph.
const PAD: i32 = 1;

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
    pub fn is_blank(&self) -> bool {
        self.coverage.iter().all(|&c| c == 0)
    }

    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        self.coverage[(y * self.width + x) as usize]
    }
}

pub struct Rasterizer {
    gray: CGColorSpace,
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
        }
    }

    /// Rasterizes one glyph at one subpixel bucket.
    ///
    /// Returns `None` for a glyph with no ink — a space, for example. Blank cells emit
    /// no instance at all, so there is nothing to store.
    pub fn rasterize(&self, font: &Font, glyph: u16, bucket: u8) -> Option<RasterGlyph> {
        let scale = font.scale();
        let rect = font.bounding_rect(glyph);
        if !rect.size.width.is_finite() || !rect.size.height.is_finite() {
            return None;
        }

        let subpixel = f64::from(bucket % SUBPIXEL_BUCKETS) / f64::from(SUBPIXEL_BUCKETS);

        // Bounding box in device pixels, padded. The right edge gets an extra pixel
        // because the subpixel shift moves ink rightwards by up to 2/3 px.
        let left = (rect.origin.x * scale).floor() as i32 - PAD;
        let right = ((rect.origin.x + rect.size.width) * scale).ceil() as i32 + PAD + 1;
        let bottom = (rect.origin.y * scale).floor() as i32 - PAD;
        let top = ((rect.origin.y + rect.size.height) * scale).ceil() as i32 + PAD;

        let width = (right - left) as u32;
        let height = (top - bottom) as u32;
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return None;
        }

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
        font.ct().draw_glyphs(&[glyph], &[position], ctx.clone());

        // A CGBitmapContext stores row 0 at the *top* of the image even though its
        // drawing origin is bottom-left, so the buffer is already in the atlas's
        // top-down order. Flipping here would invert every glyph.
        let stride = width as usize;
        let coverage = ctx.data()[..stride * height as usize].to_vec();

        Some(RasterGlyph {
            coverage,
            width,
            height,
            left,
            // `top` is measured up from the baseline; the grid's y runs down.
            top: -top,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font() -> Font {
        Font::new(15.0, 2.0).expect("no usable monospace font")
    }

    #[test]
    fn a_letter_rasterizes_with_ink() {
        let f = font();
        let g = f.glyph('M').unwrap();
        let r = Rasterizer::new().rasterize(&f, g, 0).expect("M must raster");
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
            let row_ink =
                |y: u32| (0..g.width).map(|x| u32::from(g.coverage_at(x, y))).sum::<u32>();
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
        assert!(r.top < 0, "M's quad top is at {}, expected above the baseline", r.top);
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
        assert_eq!((a.width, a.height), (c.width, c.height), "same box expected");
        assert_ne!(
            a.coverage, c.coverage,
            "bucket 0 and bucket 2 are identical — subpixel positioning is being quantized away"
        );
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
        assert!(c0 < c1 && c1 < c2, "centroids not increasing: {c0} {c1} {c2}");
        assert!(
            (c2 - c0) < 1.0,
            "bucket 2 shifted by {} px, expected under one pixel",
            c2 - c0
        );
    }
}
