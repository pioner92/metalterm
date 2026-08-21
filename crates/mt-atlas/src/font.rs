//! Font loading and cell metrics.
//!
//! CoreText is used to rasterize individual glyphs and nothing else — never for line
//! layout. The grid is the layout.

use core_graphics::geometry::CGRect;
use core_text::font::CTFont;
use core_text::font_descriptor::kCTFontDefaultOrientation;

/// Fallback chain from the handoff (README, "Assets"). JetBrains Mono is the design
/// font; the others keep the app usable if it is missing.
///
/// Still a `const`, and deliberately: the only thing a user's `font.family` does to it is
/// go in front of it — see [`preferred_chain`] — and the settings window's own chrome
/// reads this array directly rather than the user's preference (`settings_ui/palette.rs`).
pub const FALLBACK_CHAIN: [&str; 4] = ["JetBrains Mono", "JetBrainsMonoNL", "SF Mono", "Menlo"];

/// The chain a user-named family produces: their name first, then [`FALLBACK_CHAIN`].
///
/// **The chain does not go away, and that is the whole of the fallback.** A name that is
/// not installed, or one that is installed and unusable, costs a failed `with_family` and
/// the next candidate opens — so `font.family` can never produce the blank grid
/// `prod-readiness.md:1640` names as the failure to avoid.
///
/// An absent, empty or whitespace-only name is no preference at all and yields the design
/// chain unchanged: that is what `font.family = ""` means in the settings file, and it is
/// the shipped default, so an install that never names a family takes byte for byte the
/// path it took before this existed.
#[must_use]
pub fn preferred_chain(preferred: Option<&str>) -> Vec<&str> {
    let mut chain: Vec<&str> = Vec::with_capacity(FALLBACK_CHAIN.len() + 1);
    if let Some(name) = preferred.map(str::trim).filter(|name| !name.is_empty()) {
        chain.push(name);
    }
    chain.extend_from_slice(&FALLBACK_CHAIN);
    chain
}

/// Installed monospace, non-colour font families, for the settings picker (`R9g-02`).
///
/// This lists what CoreText reports as **installed** — `FALLBACK_CHAIN` does not appear
/// here unless the machine happens to have it, because the chain is the fallback a
/// missing choice falls through to, not a menu of choices. A family is offered only if
/// CoreText's own `kCTFontMonoSpaceTrait` says so on its resolved face — the same
/// trait-read shape as [`Font::is_colour`], not a name heuristic — and colour/symbol
/// faces (Apple Color Emoji) are dropped by the same trait read: a picker that offered
/// a colour face as the grid font would be a bug report, not a choice. Sorted
/// alphabetically; pinning the current value to the top is the caller's job — this
/// function does not know what is currently selected.
///
/// Not for a hot path: one call per settings-window open, cached by the caller
/// (`settings_ui`'s picker state) for as long as the window stays open. CoreText's family
/// enumeration and one `CTFont` construction per family are not free, and the list cannot
/// change while the window is up.
#[must_use]
pub fn installed_monospace_families() -> Vec<String> {
    use core_text::font_descriptor::{SymbolicTraitAccessors, kCTFontColorGlyphsTrait};

    let mut families: Vec<String> = core_text::font_manager::copy_available_font_family_names()
        .iter()
        .filter_map(|name| {
            let name = name.to_string();
            let ct = core_text::font::new_from_name(&name, 12.0).ok()?;
            // CoreText substitutes silently on a match failure (`with_family`'s own
            // comment, above) — verify the resolved face is actually the family being
            // asked about before trusting its traits, or a substitution reads as
            // "Helvetica is monospace" instead of "this name didn't resolve".
            if !family_matches(&name, &ct.family_name()) {
                return None;
            }
            let traits = ct.symbolic_traits();
            let colour = traits & kCTFontColorGlyphsTrait != 0;
            (traits.is_monospace() && !colour).then_some(name)
        })
        .collect();
    families.sort();
    families.dedup();
    families
}

/// Narrows `families` to the ones containing `query`, with spacing and case folded out
/// ([`family_equals`]'s normalisation, a **substring** test rather than an equality one).
///
/// A picker's search box is meant to find "mono" inside "JetBrains Mono", not only names
/// that begin with it. An empty or all-whitespace `query` matches everything — that is
/// the state the list opens in — and a query matching nothing returns an empty `Vec`,
/// which is legal and not an error: it means "keep typing, or press Escape". Input order
/// is preserved, so a sorted list stays sorted.
///
/// One allocation, for the result. Called once per keystroke while the list is open,
/// never per frame and never per glyph.
#[must_use]
pub fn filter_families<'a>(families: &'a [String], query: &str) -> Vec<&'a str> {
    let query = norm_family(query);
    if query.is_empty() {
        return families.iter().map(String::as_str).collect();
    }
    families
        .iter()
        .map(String::as_str)
        .filter(|family| norm_family(family).contains(&query))
        .collect()
}

/// The family `name` actually resolves to, read the same chain the grid does
/// ([`Font::preferred`]), but only when it differs from what was typed.
///
/// `None` means "nothing to say": an empty name (no preference set) or a name that
/// already names the resolved family. `Some` is `R9g-02`'s whole point — a typed name
/// that silently fell back to [`FALLBACK_CHAIN`] is no longer invisible.
///
/// Not for a hot path: this opens a `CTFont` to read its resolved family, same cost as
/// [`Font::preferred`] itself. Call it once per commit or once per settings-window open
/// (the caller in `mt-shell` caches by input string), never per draw or per keystroke.
#[must_use]
pub fn resolved_family_if_different(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let font = Font::preferred(Some(trimmed), 12.0, 1.0).ok()?;
    let resolved = font.family().to_string();
    if family_matches(trimmed, &resolved) {
        None
    } else {
        Some(resolved)
    }
}

/// The one vertical unit in the feed, by design.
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
    colour: bool,
}

impl Font {
    /// Loads the first available font in the fallback chain.
    ///
    /// `size` is in points, `scale` is the backing scale factor.
    pub fn new(size: f64, scale: f64) -> Result<Self, FontError> {
        Self::preferred(None, size, scale)
    }

    /// The first face that opens out of [`preferred_chain`] — a user's `font.family` ahead
    /// of the design chain, and the design chain behind it.
    ///
    /// One walk, not two: [`Self::new`] is this with no preference, so the fallback a
    /// named family falls through to is the same code the default path already ran.
    pub fn preferred(preferred: Option<&str>, size: f64, scale: f64) -> Result<Self, FontError> {
        for name in preferred_chain(preferred) {
            if let Ok(font) = Self::with_family(name, size, scale) {
                return Ok(font);
            }
        }
        Err(FontError::NoneAvailable)
    }

    /// Loads the first face in the fallback chain at a **CoreText weight** — 0.0 is
    /// regular, 0.23 is medium, 0.4 is bold.
    ///
    /// This is how the design's "weight 600" is served without adding a fifth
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
        let ct =
            core_text::font::new_from_name(name, size).map_err(|_| FontError::NoneAvailable)?;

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
        // By design col = T · 0.60, never rounded.
        let cell_width = size * CELL_WIDTH_RATIO;
        let cell_height = (size * LINE_HEIGHT_RATIO).round();

        let (ascent, descent) = (ct.ascent(), ct.descent());
        // Centre the font's ink box inside the taller line box, then snap the baseline
        // to a whole device pixel: baselines live on a fixed grid, which is what lets
        // the atlas skip vertical subpixel variants.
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

        // Asked of CoreText rather than inferred from the family name: "Apple Color
        // Emoji" is one colour face of many, and a user's `font.family` can itself be
        // one. The trait covers sbix, COLR and CBDT alike, which is why it is the query
        // and a table probe is not.
        let colour = {
            use core_text::font_descriptor::kCTFontColorGlyphsTrait;
            ct.symbolic_traits() & kCTFontColorGlyphsTrait != 0
        };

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
            colour,
        }
    }

    /// Whether this face draws in colour — a bitmap or vector colour font.
    ///
    /// Read once at open, not per glyph: the answer cannot change under a `CTFont`, and
    /// this is consulted on the atlas's per-character path.
    pub fn is_colour(&self) -> bool {
        self.colour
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
    /// the design, which every pill, keycap and caption width derives from.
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

/// Spaces and case folded out, which is the only form these two comparisons agree on:
/// CoreText normalizes family names, so `JetBrainsMonoNL` comes back as
/// "JetBrains Mono NL".
fn norm_family(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

/// Whether `actual` is the family `requested` asked for — a **prefix** test, because a
/// request for `JetBrainsMonoNL` is satisfied by CoreText's `JetBrains Mono NL`.
///
/// Loader-side only. It is deliberately loose, and that makes it the wrong test for
/// "is this the selected one" — see [`family_equals`].
fn family_matches(requested: &str, actual: &str) -> bool {
    norm_family(actual).starts_with(&norm_family(requested))
}

/// Whether two family names denote the same family, ignoring spacing and case.
///
/// `R9g-02` needs this and [`family_matches`] will not do: the picker ticks the family
/// in force, and a prefix test ticks **every** family the current value is a prefix of —
/// selecting "JetBrains Mono" put a checkmark on `JetBrains Mono NL`,
/// `JetBrainsMono Nerd Font Mono` and `JetBrainsMonoNL Nerd Font Mono` as well. Spotted
/// by the owner's screenshot, not by a test, which is why one follows.
#[must_use]
pub fn family_equals(a: &str, b: &str) -> bool {
    norm_family(a) == norm_family(b)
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
    /// the design is derived from. The grid has never needed it — everything is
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

    /// The user's name goes in front and the chain stays behind it.
    #[test]
    fn a_named_family_leads_the_chain_and_an_empty_one_does_not() {
        assert_eq!(preferred_chain(Some("Iosevka"))[0], "Iosevka");
        assert_eq!(
            preferred_chain(Some("Iosevka")).len(),
            FALLBACK_CHAIN.len() + 1
        );
        assert_eq!(preferred_chain(Some("Iosevka"))[1..], FALLBACK_CHAIN[..]);
        // The three spellings of "no preference" a settings file can hold.
        for none in [None, Some(""), Some("   ")] {
            assert_eq!(
                preferred_chain(none)[..],
                FALLBACK_CHAIN[..],
                "{none:?} was treated as a family name"
            );
        }
    }

    /// **`font.family`'s first failure mode, measured rather than assumed** (`R9b-05`):
    /// a name this machine does not have.
    ///
    /// `prod-readiness.md:1640` — "do not fail to a blank grid" — and a blank grid is
    /// exactly what an unchecked fallback produces, because `with_family` rejects the
    /// substitution and hands back an `Err` nobody downstream can draw.
    #[test]
    fn an_uninstalled_family_falls_through_to_the_design_chain() {
        let named = Font::preferred(Some("NoSuchFontFamilyXYZ"), 15.0, 2.0)
            .expect("an uninstalled family produced no font at all — this is the blank grid");
        let design = Font::new(15.0, 2.0).expect("no usable monospace font on this system");
        assert_eq!(
            named.family(),
            design.family(),
            "an uninstalled name resolved somewhere other than the design chain"
        );
        assert!(named.glyph('M').is_some(), "the fallback face draws no 'M'");
        println!(
            "uninstalled 'NoSuchFontFamilyXYZ' -> {} · cell {:.2}x{:.2} pt",
            named.family(),
            named.cell_width(),
            named.cell_height()
        );
    }

    /// **The second failure mode, and it fails differently** (`R9b-05`): a family that is
    /// really installed and is not monospaced.
    ///
    /// `with_family` cannot see it — the family *does* match, so nothing errors and the
    /// fallback above never runs. What saves the grid is that the cell is not measured
    /// from the face at all: `from_ct` computes `size × CELL_WIDTH_RATIO`, so a
    /// proportional family gives a **misaligned** grid rather than a blank or a
    /// re-flowed one. That is the measured answer to "does this need a monospace check",
    /// and the answer is no — a check would refuse a face the user asked for in order to
    /// prevent an effect they can see and undo.
    #[test]
    fn a_proportional_family_is_accepted_and_does_not_move_the_cell() {
        let Ok(proportional) = Font::preferred(Some("Helvetica"), 15.0, 2.0) else {
            eprintln!("Helvetica unavailable; skipping");
            return;
        };
        assert_eq!(
            proportional.family(),
            "Helvetica",
            "a real, installed family was not honoured"
        );
        let design = Font::new(15.0, 2.0).unwrap();
        assert_eq!(
            (proportional.cell_width(), proportional.cell_height()),
            (design.cell_width(), design.cell_height()),
            "the cell moved with the face — the grid's column width is supposed to be \
              `size * CELL_WIDTH_RATIO` and nothing else"
        );
        assert!(proportional.glyph('M').is_some(), "no ink from Helvetica");
        println!(
            "proportional 'Helvetica' -> {} · cell {:.2}x{:.2} pt (design {} · {:.2}x{:.2})",
            proportional.family(),
            proportional.cell_width(),
            proportional.cell_height(),
            design.family(),
            design.cell_width(),
            design.cell_height()
        );
    }

    /// What a user actually sees when they name a proportional family, as a number.
    ///
    /// The grid draws at `pad_x + col * cell_w` and the cell is a constant ratio of the
    /// size, so the face's own advances are ignored: Helvetica's `M` is wider than the
    /// cell and its `i` far narrower, and neither moves the column. That is a
    /// **misalignment the user can see and undo** — not the blank grid
    /// `prod-readiness.md:1640` names — and it is why `font.family` ships with a fallback
    /// and no monospace check: a check would refuse a face they asked for, to prevent an
    /// effect they can already judge for themselves.
    ///
    /// It does falsify one premise [`Font::advance`] rests on. That ASCII short-circuit
    /// reads "every face in `FALLBACK_CHAIN` is monospaced", which stays true of the
    /// chain and stops being true of the **resolved grid face** the moment a user names a
    /// proportional one. Nothing is wrong today, and the reason is a constructor rather
    /// than a convention: `advance` is what the output-element kit measures pill labels
    /// and keycaps with, and those faces come from `Atlas::face_set_for`, which opens
    /// every size class through [`FontSet::new_weighted`](crate::FontSet::new_weighted) —
    /// the chain, never the preference. The grid's own set is `face_sets[0]` and the kit
    /// reaches it only through `face_set`'s 257th-class fallback, already documented
    /// there as a cosmetic wrong. Point the kit at the grid face and this becomes a real
    /// defect: Helvetica advances `M` 11.66 pt where a layout reserves 8.40.
    #[test]
    fn a_proportional_family_misaligns_the_cell_rather_than_blanking_it() {
        let Ok(face) = Font::preferred(Some("Helvetica"), 14.0, 2.0) else {
            eprintln!("Helvetica unavailable; skipping");
            return;
        };
        let cell = face.cell_width();
        let advances: Vec<(char, f64)> = "MWil."
            .chars()
            .map(|c| {
                (
                    c,
                    advance_of(face.ct(), c).expect("Helvetica cannot measure ASCII"),
                )
            })
            .collect();
        println!("Helvetica @14pt · cell {cell:.2} pt · advances {advances:.2?}");
        assert!(
            advances.iter().any(|&(_, a)| (a - cell).abs() > 0.5),
            "Helvetica's advances all match the monospace cell — not a proportional face"
        );
    }

    /// `R9g-02`: the picker's list must contain what it is supposed to contain, not just
    /// be non-empty — a family a real user would look for and expect to find.
    #[test]
    fn installed_monospace_families_includes_known_system_faces() {
        let families = installed_monospace_families();
        assert!(
            families.iter().any(|f| f == "Menlo"),
            "Menlo missing from {families:?}"
        );
        assert!(
            families.iter().any(|f| f == "Monaco"),
            "Monaco missing from {families:?}"
        );
    }

    /// Positive control for the exclusion test below (METHOD §6): if this machine had no
    /// colour or proportional font installed at all, an exclusion test that finds none
    /// would witness nothing. Apple Color Emoji and Helvetica ship with every macOS
    /// install, so their absence from the filtered list below is a real exclusion.
    #[test]
    fn the_exclusion_test_has_something_to_exclude() {
        let all: Vec<String> = core_text::font_manager::copy_available_font_family_names()
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(
            all.iter().any(|f| f == "Apple Color Emoji"),
            "no colour face installed — the exclusion test below cannot be trusted"
        );
        assert!(
            all.iter().any(|f| f == "Helvetica"),
            "no proportional face installed — the exclusion test below cannot be trusted"
        );
    }

    #[test]
    fn installed_monospace_families_excludes_colour_and_proportional_faces() {
        let families = installed_monospace_families();
        assert!(
            !families.iter().any(|f| f == "Apple Color Emoji"),
            "a colour face leaked into the picker list: {families:?}"
        );
        assert!(
            !families.iter().any(|f| f == "Helvetica"),
            "a proportional face leaked into the picker list: {families:?}"
        );
    }

    #[test]
    fn installed_monospace_families_is_sorted_and_deduped() {
        let families = installed_monospace_families();
        let mut sorted = families.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            families, sorted,
            "picker list is not alphabetical or has duplicates"
        );
    }

    /// METHOD §6's positive control for the filter: a narrowing function witnesses
    /// nothing unless it is shown returning **both** a non-empty and an empty result.
    /// Both readings are here, plus the "everything" case the list opens in.
    #[test]
    fn filter_families_narrows_and_can_return_both_everything_and_nothing() {
        let families = vec![
            String::from("JetBrains Mono"),
            String::from("JetBrains Mono NL"),
            String::from("Menlo"),
        ];
        // Opened, nothing typed: the whole list.
        assert_eq!(filter_families(&families, "").len(), 3);
        assert_eq!(filter_families(&families, "   ").len(), 3);
        // Substring, not prefix — "mono" sits in the middle of the JetBrains names.
        assert_eq!(
            filter_families(&families, "mono"),
            vec!["JetBrains Mono", "JetBrains Mono NL"]
        );
        // Spacing and case folded out, the same normalisation `family_equals` uses.
        assert_eq!(filter_families(&families, "jet brains").len(), 2);
        assert_eq!(filter_families(&families, "MENLO"), vec!["Menlo"]);
        // Matching nothing is legal, and it is the control that proves the assertions
        // above could have failed.
        assert!(filter_families(&families, "xyz-nonexistent").is_empty());
    }

    /// `R9g-02`: the picker's checkmark. The loader's prefix test is deliberately loose
    /// and ticked four families at once for one selected value — every name the current
    /// value is a prefix of. This is the pair of assertions that separates the two: the
    /// prefix half must still say yes (it is what the loader needs), and the equality
    /// half must say no (it is what the tick needs). A test that only checked
    /// `family_equals` would pass against a `family_equals` that was secretly the prefix
    /// test, so both readings are here.
    #[test]
    fn family_equals_is_exact_where_family_matches_is_a_prefix() {
        // The bug, verbatim: these are the four the screenshot showed ticked.
        for other in [
            "JetBrains Mono NL",
            "JetBrainsMono Nerd Font Mono",
            "JetBrainsMonoNL Nerd Font Mono",
        ] {
            assert!(
                family_matches("JetBrains Mono", other),
                "the loader's prefix test must still accept {other:?}"
            );
            assert!(
                !family_equals("JetBrains Mono", other),
                "{other:?} was ticked as though it were JetBrains Mono"
            );
        }
        // Still the same family across spacing and case, which is the whole reason a
        // bare `==` is not enough — the file may hold either spelling.
        assert!(family_equals("JetBrains Mono", "JetBrainsMono"));
        assert!(family_equals("jetbrains mono", "JetBrains Mono"));
        assert!(family_equals("JetBrains Mono", "JetBrains Mono"));
    }

    /// A name this machine has, spelled exactly: nothing to report.
    #[test]
    fn resolved_family_if_different_is_none_for_an_installed_exact_name() {
        assert_eq!(resolved_family_if_different("Menlo"), None);
        assert_eq!(resolved_family_if_different(""), None);
        assert_eq!(resolved_family_if_different("   "), None);
    }

    /// A name nothing on this machine has: falls back to the chain, and says so —
    /// `R9b-05`'s silent fallback made visible, which is `R9g-02`'s whole point.
    #[test]
    fn resolved_family_if_different_names_the_fallback_for_an_unknown_family() {
        let resolved = resolved_family_if_different("Definitely Not A Real Font Family 12345");
        let resolved = resolved.expect("an unknown family must resolve to the fallback chain");
        assert!(
            FALLBACK_CHAIN.iter().any(|f| family_matches(f, &resolved)),
            "resolved to {resolved:?}, not a member of the fallback chain"
        );
    }
}
