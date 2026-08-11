//! Font loading and cell metrics.
//!
//! CoreText is used to rasterize individual glyphs and nothing else — never for line
//! layout. The grid is the layout (RENDERER §12).

use core_graphics::geometry::CGRect;
use core_text::font::CTFont;
use core_text::font_descriptor::kCTFontDefaultOrientation;

/// Fallback chain from the handoff (README, "Assets"). JetBrains Mono is the design
/// font; the others keep the app usable if it is missing.
pub const FALLBACK_CHAIN: [&str; 4] = ["JetBrains Mono", "JetBrainsMonoNL", "SF Mono", "Menlo"];

/// `LAYOUT_SCALE.md` §1.1: the one vertical unit in the feed.
pub const LINE_HEIGHT_RATIO: f64 = 1.74;

/// JetBrains Mono's authored terminal advance. It deliberately remains fractional;
/// measuring a fallback face here would let the grid drift when the installed fallback
/// differs from the bundled design face.
pub const CELL_WIDTH_RATIO: f64 = 0.60;

#[derive(Debug)]
pub enum FontError {
    NoneAvailable,
}

impl std::fmt::Display for FontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoneAvailable => write!(
                f,
                "none of the fallback fonts could be loaded: {}",
                FALLBACK_CHAIN.join(", ")
            ),
        }
    }
}

impl std::error::Error for FontError {}

pub struct Font {
    ct: CTFont,
    family: String,
    size: f64,
    scale: f64,
    cell_width: f64,
    cell_height: f64,
    baseline: f64,
    ascent: f64,
    descent: f64,
    underline_offset: f64,
    underline_thickness: f64,
    strike_offset: f64,
}

impl Font {
    /// Loads the first available font in the fallback chain.
    ///
    /// `size` is in points, `scale` is the backing scale factor.
    pub fn new(size: f64, scale: f64) -> Result<Self, FontError> {
        for name in FALLBACK_CHAIN {
            if let Ok(font) = Self::with_family(name, size, scale) {
                return Ok(font);
            }
        }
        Err(FontError::NoneAvailable)
    }

    /// Loads the first face in the fallback chain at a **CoreText weight** — 0.0 is
    /// regular, 0.23 is medium, 0.4 is bold.
    ///
    /// This is how OUTPUT_ELEMENTS §3.1's "weight 600" is served without adding a fifth
    /// [`Style`](crate::Style): `STYLES` is baked into fallback `FontId` arithmetic, and
    /// a fifth face would renumber every id already baked into a `GlyphKey`.
    pub fn new_weighted(size: f64, scale: f64, weight: f64) -> Result<Self, FontError> {
        for name in FALLBACK_CHAIN {
            if let Ok(font) = Self::with_family_weighted(name, size, scale, weight) {
                return Ok(font);
            }
        }
        Err(FontError::NoneAvailable)
    }

    fn with_family_weighted(
        name: &str,
        size: f64,
        scale: f64,
        weight: f64,
    ) -> Result<Self, FontError> {
        use core_foundation::base::TCFType;
        use core_foundation::dictionary::CFDictionary;
        use core_foundation::number::CFNumber;
        use core_foundation::string::CFString;
        use core_text::font::new_from_descriptor;
        use core_text::font_descriptor::{
            kCTFontFamilyNameAttribute, kCTFontTraitsAttribute, kCTFontWeightTrait,
            new_from_attributes,
        };

        let traits = CFDictionary::from_CFType_pairs(&[(
            unsafe { CFString::wrap_under_get_rule(kCTFontWeightTrait) },
            CFNumber::from(weight).as_CFType(),
        )]);
        let attributes = CFDictionary::from_CFType_pairs(&[
            (
                unsafe { CFString::wrap_under_get_rule(kCTFontFamilyNameAttribute) },
                CFString::new(name).as_CFType(),
            ),
            (
                unsafe { CFString::wrap_under_get_rule(kCTFontTraitsAttribute) },
                traits.as_CFType(),
            ),
        ]);
        let ct = new_from_descriptor(&new_from_attributes(&attributes), size);

        // Descriptor matching never fails — an unknown family comes back as Helvetica,
        // measured on this machine. So the family is verified, exactly as
        // `with_family` verifies the name-based path.
        let family = ct.family_name();
        if !family_matches(name, &family) {
            return Err(FontError::NoneAvailable);
        }

        Ok(Self::from_ct(ct, family, size, scale))
    }

    pub fn with_family(name: &str, size: f64, scale: f64) -> Result<Self, FontError> {
        let ct = core_text::font::new_from_name(name, size).map_err(|_| FontError::NoneAvailable)?;

        // CoreText substitutes silently when a family is missing, so verify we got what
        // we asked for rather than trusting the call to fail.
        let family = ct.family_name();
        if !family_matches(name, &family) {
            return Err(FontError::NoneAvailable);
        }

        Ok(Self::from_ct(ct, family, size, scale))
    }

    /// Wraps a face that is **not** the metrics authority: a bold or italic cut, or a
    /// fallback font CoreText substituted.
    ///
    /// Its metrics are computed all the same — the rasterizer needs its baseline — but
    /// the grid must never read `cell_width` from one of these. A CJK fallback has a
    /// different advance, and deriving the column from it would make the grid's width
    /// depend on which script happened to be on screen. `FontSet::primary` is the only
    /// sanctioned source.
    pub fn from_variant(ct: CTFont, size: f64, scale: f64) -> Self {
        let family = ct.family_name();
        Self::from_ct(ct, family, size, scale)
    }

    fn from_ct(ct: CTFont, family: String, size: f64, scale: f64) -> Self {
        // `LAYOUT_SCALE.md`: col = T · 0.60, never rounded.
        let cell_width = size * CELL_WIDTH_RATIO;
        let cell_height = (size * LINE_HEIGHT_RATIO).round();

        let (ascent, descent) = (ct.ascent(), ct.descent());
        // Centre the font's ink box inside the taller line box, then snap the baseline
        // to a whole device pixel: baselines live on a fixed grid, which is what lets
        // the atlas skip vertical subpixel variants (RENDERER §2).
        let leading = (cell_height - (ascent + descent)).max(0.0);
        let baseline = snap(ascent + leading / 2.0, scale);

        // CoreText reports the underline position as a negative offset from the
        // baseline; the grid wants a downward offset from the cell top.
        let underline_offset = snap(baseline - ct.underline_position(), scale);
        let underline_thickness = (ct.underline_thickness() * scale).round().max(1.0) / scale;

        // Strike-through sits at half the x-height above the baseline, which is where
        // it crosses lowercase text rather than skimming its top or bottom. Fonts do
        // not publish a strike position the way they publish an underline one.
        let x_height = if ct.x_height() > 0.0 {
            ct.x_height()
        } else {
            ascent * 0.5
        };
        let strike_offset = snap(baseline - x_height / 2.0, scale);

        Self {
            ct,
            family,
            size,
            scale,
            cell_width,
            cell_height,
            baseline,
            ascent,
            descent,
            underline_offset,
            underline_thickness,
            strike_offset,
        }
    }

    pub fn ct(&self) -> &CTFont {
        &self.ct
    }
    pub fn family(&self) -> &str {
        &self.family
    }
    pub fn size(&self) -> f64 {
        self.size
    }
    pub fn scale(&self) -> f64 {
        self.scale
    }
    /// Fractional by design. Rounding it is what makes long lines drift.
    pub fn cell_width(&self) -> f64 {
        self.cell_width
    }
    pub fn cell_height(&self) -> f64 {
        self.cell_height
    }
    /// Distance from the cell top down to the baseline, in points.
    pub fn baseline(&self) -> f64 {
        self.baseline
    }
    /// Height of the glyph box above the baseline, in points.
    pub fn ascent(&self) -> f64 {
        self.ascent
    }
    /// Depth of the glyph box below the baseline, in points.
    pub fn descent(&self) -> f64 {
        self.descent
    }
    pub fn underline_offset(&self) -> f64 {
        self.underline_offset
    }
    pub fn underline_thickness(&self) -> f64 {
        self.underline_thickness
    }

    /// Distance from the cell top down to the strike-through rule, in points.
    pub fn strike_offset(&self) -> f64 {
        self.strike_offset
    }

    /// Maps a character to a glyph id, or `None` when this font has no glyph for it.
    ///
    /// A codepoint above the BMP is two UTF-16 units and both must be handed over:
    /// CoreText maps the pair to one glyph and reports it in the first position, with 0
    /// in the second. Passing only the lead unit asks for an unpaired surrogate, which
    /// no font maps — that is why every emoji used to look missing.
    pub fn glyph(&self, c: char) -> Option<u16> {
        let mut utf16 = [0u16; 2];
        let units = c.encode_utf16(&mut utf16).len();
        let mut glyphs = [0u16; 2];
        let ok = unsafe {
            self.ct
                .get_glyphs_for_characters(utf16.as_ptr(), glyphs.as_mut_ptr(), units as isize)
        };
        // Glyph 0 is .notdef — a miss, not a result.
        (ok && glyphs[0] != 0).then_some(glyphs[0])
    }

    /// Width of `text` in points on this face — `textWidth(label, size, weight)` from
    /// OUTPUT_ELEMENTS §3, which every pill, keycap and caption width derives from.
    ///
    /// This is a real measurement, not `len() * cell_width`: the UI face is a different
    /// size from the grid's, and a wide CJK glyph genuinely advances two cells. Chars
    /// the face cannot measure — anything outside the BMP, or unmapped — fall back to
    /// one cell, which is what the grid would give them anyway.
    ///
    /// Cost is two CoreText calls per char. Callers measure when an element's payload is
    /// built, never per frame.
    pub fn text_width(&self, text: &str) -> f64 {
        text.chars().map(|c| self.advance(c)).sum()
    }

    /// Advance of one character in points. Chars the face cannot measure fall back to
    /// one cell — the pen must keep moving whatever it is asked to draw.
    ///
    /// ASCII short-circuits to `cell_width` without touching CoreText. Every face in
    /// `FALLBACK_CHAIN` is monospaced, so for ASCII the two answers are identical —
    /// `tests::the_font_is_monospace` is what pins that. It matters because the element
    /// kit lays text out on the frame clock, and `advance_of` is two FFI calls a
    /// character: for a 20-character label that is 40 calls a frame against zero.
    #[inline]
    pub fn advance(&self, c: char) -> f64 {
        if c.is_ascii() {
            return self.cell_width;
        }
        advance_of(&self.ct, c).unwrap_or(self.cell_width)
    }

    pub fn bounding_rect(&self, glyph: u16) -> CGRect {
        self.ct
            .get_bounding_rects_for_glyphs(kCTFontDefaultOrientation, &[glyph])
    }
}

/// Snaps a point value to a whole device pixel.
pub fn snap(points: f64, scale: f64) -> f64 {
    (points * scale).round() / scale
}

fn advance_of(ct: &CTFont, c: char) -> Option<f64> {
    let mut utf16 = [0u16; 2];
    if c.encode_utf16(&mut utf16).len() != 1 {
        return None;
    }
    let mut glyph = [0u16; 1];
    let ok = unsafe { ct.get_glyphs_for_characters(utf16.as_ptr(), glyph.as_mut_ptr(), 1) };
    if !ok {
        return None;
    }
    let mut advance = [core_graphics::geometry::CGSize::new(0.0, 0.0); 1];
    unsafe {
        ct.get_advances_for_glyphs(
            kCTFontDefaultOrientation,
            glyph.as_ptr(),
            advance.as_mut_ptr(),
            1,
        );
    }
    (advance[0].width > 0.0).then_some(advance[0].width)
}

/// CoreText normalizes family names, so `JetBrainsMonoNL` comes back as
/// "JetBrains Mono NL". Compare with spaces and case folded out.
fn family_matches(requested: &str, actual: &str) -> bool {
    let norm = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    norm(actual).starts_with(&norm(requested))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_something_from_the_fallback_chain() {
        let font = Font::new(15.0, 2.0).expect("no usable monospace font on this system");
        assert!(font.cell_width() > 0.0);
        assert!(font.cell_height() > 0.0);
        println!("resolved font: {} @ {}pt", font.family(), font.size());
    }

    #[test]
    fn cell_metrics_follow_the_design_tokens() {
        let font = Font::new(15.0, 2.0).unwrap();
        // row = round(T · 1.74). At 15 pt that is 26.
        assert_eq!(font.cell_height(), 26.0);
        assert_eq!(font.cell_width(), 9.0);
        // cellWidth must stay fractional — rounding it makes long lines drift.
        assert!(font.cell_width() > 0.0 && font.cell_width() < 15.0);
    }

    #[test]
    fn the_font_is_monospace() {
        let font = Font::new(15.0, 2.0).unwrap();
        let m = advance_of(font.ct(), 'M').unwrap();
        for c in ['i', 'W', '.', '0', '@'] {
            let a = advance_of(font.ct(), c).unwrap();
            assert!(
                (a - m).abs() < 1e-6,
                "{c:?} advances {a}, but 'M' advances {m} — the font is not monospace"
            );
        }
    }

    /// `textWidth(label, size, weight)` is what every pill, keycap and caption width in
    /// OUTPUT_ELEMENTS §3 is derived from. The grid has never needed it — everything is
    /// `pad_x + col * cell_w` — so it is measured here rather than assumed.
    #[test]
    fn text_width_measures_the_face_it_is_asked_about() {
        let font = Font::new(15.0, 2.0).unwrap();
        assert_eq!(font.text_width(""), 0.0, "an empty label has no width");
        // The design font is monospaced, so this is exact, not approximate.
        assert!(
            (font.text_width("MMM") - font.cell_width() * 3.0).abs() < 1e-9,
            "three cells wide: got {}, cell_width {}",
            font.text_width("MMM"),
            font.cell_width()
        );
    }

    /// The point of the API: a 10 pt UI face must not report the 15 pt grid's width.
    /// Reusing `cell_width` for element labels would make every pill the wrong size.
    #[test]
    fn text_width_scales_with_the_font_size() {
        let grid = Font::new(15.0, 2.0).unwrap();
        let ui = Font::new(10.0, 2.0).unwrap();
        let label = "queued";
        assert!(
            ui.text_width(label) < grid.text_width(label),
            "10 pt measured {} but 15 pt measured {}",
            ui.text_width(label),
            grid.text_width(label)
        );
        // Monospace: the ratio is the size ratio, within the font's own rounding.
        let ratio = ui.text_width(label) / grid.text_width(label);
        assert!(
            (ratio - 10.0 / 15.0).abs() < 0.01,
            "width should scale with size, ratio was {ratio}"
        );
    }

    #[test]
    fn the_baseline_lands_on_a_whole_device_pixel() {
        for scale in [1.0, 2.0] {
            let font = Font::new(15.0, scale).unwrap();
            let px = font.baseline() * scale;
            assert!(
                (px - px.round()).abs() < 1e-9,
                "baseline {} is not pixel-aligned at scale {scale}",
                font.baseline()
            );
        }
    }

    #[test]
    fn the_rules_sit_where_they_belong_in_the_cell() {
        let font = Font::new(15.0, 2.0).unwrap();
        assert!(
            font.strike_offset() < font.baseline(),
            "strike-through must cross the glyph, not sit on the baseline"
        );
        assert!(
            font.underline_offset() > font.baseline(),
            "underline must sit below the baseline"
        );
        assert!(
            font.underline_offset() < font.cell_height(),
            "underline fell out of the cell"
        );
        assert!(font.underline_thickness() >= 1.0 / font.scale());
    }

    #[test]
    fn the_baseline_leaves_room_for_descenders() {
        let font = Font::new(15.0, 2.0).unwrap();
        assert!(font.baseline() > 0.0);
        assert!(
            font.baseline() < font.cell_height(),
            "baseline {} is below the cell bottom {}",
            font.baseline(),
            font.cell_height()
        );
    }

    #[test]
    fn glyph_lookup_distinguishes_present_from_missing() {
        let font = Font::new(15.0, 2.0).unwrap();
        assert!(font.glyph('M').is_some());
        assert!(font.glyph(' ').is_some());
        // U+E000 is a private-use codepoint no plain monospace font maps.
        assert!(font.glyph('\u{E000}').is_none());
    }

    /// A codepoint above the BMP needs both halves of its surrogate pair handed to
    /// CoreText. Passing only the lead unit asks for an unpaired surrogate, which no
    /// font maps — so every emoji looked "missing" regardless of the font.
    #[test]
    fn an_astral_codepoint_resolves_in_a_font_that_has_it() {
        let Ok(font) = Font::with_family("Apple Color Emoji", 15.0, 2.0) else {
            eprintln!("Apple Color Emoji unavailable; skipping");
            return;
        };
        assert!(
            font.glyph('🚀').is_some(),
            "U+1F680 is in this font but did not resolve"
        );
        assert!(font.glyph('\u{10FFFF}').is_none(), "unassigned plane 16");
    }

    #[test]
    fn a_missing_family_is_rejected_rather_than_silently_substituted() {
        let r = Font::with_family("NoSuchFontFamilyXYZ", 15.0, 2.0);
        assert!(r.is_err(), "CoreText substitution was not caught");
    }
}
