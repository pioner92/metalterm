//! The family of faces a terminal draws with, and the per-character resolution that
//! picks one.
//!
//! Three things live here that cannot live in [`Font`](crate::font::Font):
//!
//! * **Faces.** Bold and italic are separate fonts, not a shader effect.
//! * **Fallback.** No monospace font covers Unicode. A codepoint the primary family
//!   lacks is looked up through CoreText's cascade, once, and remembered.
//! * **Metrics authority.** Only the primary regular face defines the cell. A fallback
//!   font has its own advance, and deriving the grid from it would make the column
//!   width depend on which script happened to be on screen.
//!
//! Resolution is on the render path — once per cell per rebuild — so printable ASCII
//! resolves through a direct table with no hashing and no round trip into CoreText.

use std::cell::OnceCell;
use std::collections::HashMap;

use core_foundation::array::CFArray;
use core_text::font::{cascade_list_for_languages, new_from_descriptor};
use core_text::font_descriptor::{
    CTFontDescriptor, CTFontSymbolicTraits, kCTFontBoldTrait, kCTFontItalicTrait,
};

use crate::font::{Font, FontError};

/// CoreText's own last-ditch font. It maps *every* codepoint to a script-hint box, so
/// it must be tried only after every real candidate — and it is why the cascade is
/// walked explicitly here rather than delegated to `CTFontCreateForString`, which hands
/// back `.LastResort` for CJK and emoji alike and would draw both as the same box.
const LAST_RESORT: &str = ".LastResort";

/// Which face of the family a cell asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Style {
    #[default]
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

/// Number of distinct faces, and the length of every per-style table here.
pub const STYLES: usize = 4;

impl Style {
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The face a cell's bold and italic attributes name.
    ///
    /// Takes booleans rather than the attribute word: the bit layout is owned by
    /// `mt-core`, and a fourth private copy of those constants is exactly how the
    /// shader and the model drift apart.
    #[inline]
    pub const fn new(bold: bool, italic: bool) -> Self {
        match (bold, italic) {
            (false, false) => Self::Regular,
            (true, false) => Self::Bold,
            (false, true) => Self::Italic,
            (true, true) => Self::BoldItalic,
        }
    }

    const fn traits(self) -> CTFontSymbolicTraits {
        match self {
            Self::Regular => 0,
            Self::Bold => kCTFontBoldTrait,
            Self::Italic => kCTFontItalicTrait,
            Self::BoldItalic => kCTFontBoldTrait | kCTFontItalicTrait,
        }
    }

    pub const ALL: [Self; STYLES] = [Self::Regular, Self::Bold, Self::Italic, Self::BoldItalic];
}

/// Index into a [`FontSet`]'s fonts. Part of the atlas key: glyph ids are per-font, so
/// two fonts in one atlas without this would silently share entries.
pub type FontId = u16;

/// Where a character was found. `glyph == 0` is .notdef — nothing has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Resolved {
    pub font: FontId,
    pub glyph: u16,
}

impl Resolved {
    pub const MISSING: Self = Self { font: 0, glyph: 0 };

    #[inline]
    pub const fn found(self) -> Option<Self> {
        if self.glyph == 0 { None } else { Some(self) }
    }
}

/// Printable ASCII, the range the direct table covers.
const ASCII_FIRST: u8 = b' ';
const ASCII_LAST: u8 = b'~';
const ASCII_COUNT: usize = (ASCII_LAST - ASCII_FIRST) as usize + 1;

pub struct FontSet {
    /// One per [`Style`]. A family without a real bold or italic reuses the regular
    /// face rather than faking one — synthetic slanting looks worse than no slant.
    faces: Vec<OnceCell<Font>>,
    /// Fallback faces, opened as new scripts appear. Never a metrics authority.
    fallback: Vec<Font>,
    /// The system cascade, in priority order. Even building its descriptors enters
    /// CoreText, so both the list and the fonts behind it are opened on demand.
    cascade: Option<CFArray<CTFontDescriptor>>,
    /// Position in `fallback` of each cascade entry that has been opened.
    cascade_open: Vec<Option<u16>>,
    /// Printable ASCII per style. Regular is resolved at construction; styled rows are
    /// filled the first time that style appears. Afterwards this costs one array index.
    ascii: Vec<[Resolved; ASCII_COUNT]>,
    /// Bit `Style::index()` is set only after that style's ASCII table is complete.
    ///
    /// A caller may ask [`Self::font`] for a well-known style id before it asks
    /// [`Self::resolve`] for a glyph. That opens the face through `OnceCell`, but it must
    /// not make `ensure_style` mistake the still-empty ASCII table for an initialized one.
    ascii_ready: u8,
    /// Everything else, resolved on first sight and remembered — including misses, so
    /// a codepoint no font has is not re-queried on every frame.
    other: HashMap<(char, Style), Resolved>,
    size: f64,
    scale: f64,
    /// The named colour emoji face, resolved once. `None` = not looked for yet,
    /// `Some(None)` = this machine has none, so we do not ask CoreText again.
    emoji: Option<Option<FontId>>,
}

/// The colour face named rather than left to the system cascade.
///
/// The cascade already finds it — the silhouette `R9k-01` was filed against is Apple's
/// own shape — so this buys **determinism, not pixels**: a machine whose cascade order a
/// font-management tool has rearranged still draws emoji from the face we chose.
const EMOJI_FAMILY: &str = "Apple Color Emoji";

/// Below this codepoint the cascade keeps its answer, whatever it is.
///
/// `▶ ™ ℹ ⚠` and friends live in Apple Color Emoji *and* in ordinary text faces, and
/// Unicode's default for them is **text** presentation. Preferring the colour face for
/// the whole BMP would turn arrows and trademark signs into emoji, which is not this
/// row's subject and would move goldens that have nothing to do with it. Everything at
/// `U+1F000` and above is emoji by default and has no text spelling to lose.
const EMOJI_PRESENTATION_FLOOR: u32 = 0x1_F000;

impl FontSet {
    pub fn new(size: f64, scale: f64) -> Result<Self, FontError> {
        Self::from_regular(Font::new(size, scale)?, size, scale)
    }

    pub fn new_with_line_height(
        size: f64,
        scale: f64,
        line_height: f64,
    ) -> Result<Self, FontError> {
        Self::from_regular(
            Font::new_with_line_height(size, scale, line_height)?,
            size,
            scale,
        )
    }

    /// A set whose regular face is a specific CoreText weight — 0.3 is semibold, the
    /// "weight 600" the design asks for on pill labels and keycaps.
    ///
    /// Bold and italic are still derived by symbolic traits from that face, so a
    /// semibold set's bold is the family's bold, not a double-weighted cut.
    pub fn new_weighted(size: f64, scale: f64, weight: f64) -> Result<Self, FontError> {
        Self::from_regular(Font::new_weighted(size, scale, weight)?, size, scale)
    }

    /// A set whose regular face is a **named** family instead of whatever the fallback
    /// chain resolves to.
    ///
    /// `new` and `new_weighted` both search [`FALLBACK_CHAIN`](crate::font::FALLBACK_CHAIN),
    /// so until this existed nothing outside this crate could pin the resolved face — which
    /// is what a test measuring a specific font's metrics needs, and what a user-chosen
    /// `font.family` will need. Errors like [`Font::with_family`] when the family is not
    /// installed; it never silently substitutes.
    pub fn with_family(name: &str, size: f64, scale: f64) -> Result<Self, FontError> {
        Self::from_regular(Font::with_grid_family(name, size, scale)?, size, scale)
    }

    pub fn with_family_and_line_height(
        name: &str,
        size: f64,
        scale: f64,
        line_height: f64,
    ) -> Result<Self, FontError> {
        Self::from_regular(
            Font::with_grid_family_and_line_height(name, size, scale, line_height)?,
            size,
            scale,
        )
    }

    /// A set built from a user's `font.family` if that family opens, and from the design
    /// chain if it does not.
    ///
    /// The difference from [`Self::with_family`] is the whole point: that one errors on a
    /// family this machine does not have, which is what a metrics test wants; this one
    /// falls through [`preferred_chain`](crate::font::preferred_chain) and always comes
    /// back with a usable set, which is what a settings row wants. A grid built from an
    /// uninstalled name is the design face, not a blank screen.
    pub fn preferred(preferred: Option<&str>, size: f64, scale: f64) -> Result<Self, FontError> {
        Self::from_regular(Font::preferred(preferred, size, scale)?, size, scale)
    }

    pub fn preferred_with_line_height(
        preferred: Option<&str>,
        size: f64,
        scale: f64,
        line_height: f64,
    ) -> Result<Self, FontError> {
        let regular = Font::preferred_with_line_height(preferred, size, scale, line_height)?;
        Self::from_regular(regular, size, scale)
    }

    fn from_regular(regular: Font, size: f64, scale: f64) -> Result<Self, FontError> {
        let mut faces = Vec::with_capacity(STYLES);
        // Keep the original regular wrapper: it alone may carry a user-selected line
        // height. Re-wrapping its CTFont as a variant would silently reset that to 1.0.
        let regular_cell = OnceCell::new();
        let _ = regular_cell.set(regular);
        faces.push(regular_cell);
        faces.resize_with(STYLES, OnceCell::new);

        let mut set = Self {
            faces,
            fallback: Vec::new(),
            cascade: None,
            cascade_open: Vec::new(),
            ascii: vec![[Resolved::MISSING; ASCII_COUNT]; STYLES],
            ascii_ready: 0,
            other: HashMap::new(),
            size,
            scale,
            emoji: None,
        };
        set.fill_ascii_style(Style::Regular);
        Ok(set)
    }

    fn fill_ascii_style(&mut self, style: Style) {
        let index = style.index();
        let table = {
            let face = self.style_face(style);
            std::array::from_fn(|i| {
                let c = char::from(ASCII_FIRST + i as u8);
                face.glyph(c).map_or(Resolved::MISSING, |glyph| Resolved {
                    font: index as FontId,
                    glyph,
                })
            })
        };
        self.ascii[index] = table;
        self.ascii_ready |= 1 << index;
    }

    fn ensure_style(&mut self, style: Style) {
        let index = style.index();
        if self.ascii_ready & (1 << index) != 0 {
            return;
        }
        self.fill_ascii_style(style);
    }

    fn style_face(&self, style: Style) -> &Font {
        let index = style.index();
        if style == Style::Regular {
            return self.faces[index]
                .get()
                .expect("the regular face is always eager");
        }
        self.faces[index].get_or_init(|| styled_face(self.primary(), style, self.size, self.scale))
    }

    fn ensure_cascade(&mut self) {
        if self.cascade.is_some() {
            return;
        }
        let cascade = cascade_list_for_languages(self.primary().ct(), &CFArray::from_CFTypes(&[]));
        self.cascade_open = vec![None; cascade.len() as usize];
        self.cascade = Some(cascade);
    }

    /// The face the grid takes its metrics from. Nothing else may define the cell.
    pub fn primary(&self) -> &Font {
        self.style_face(Style::Regular)
    }

    pub fn size(&self) -> f64 {
        self.size
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// The font behind a [`FontId`]. Panics only on an id this set never issued.
    pub fn font(&self, id: FontId) -> &Font {
        let id = usize::from(id);
        if id < STYLES {
            self.style_face(Style::ALL[id])
        } else {
            &self.fallback[id - STYLES]
        }
    }

    /// How many fonts this set has opened. Fallback discovery grows it.
    pub fn len(&self) -> usize {
        self.faces
            .iter()
            .filter(|face| face.get().is_some())
            .count()
            + self.fallback.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// Finds the font that can draw `c` in `style`, opening a fallback face if the
    /// family cannot.
    ///
    /// The answer is memoized either way: a miss is as expensive to recompute as a hit,
    /// and box-drawing characters missing from a font would otherwise re-enter the
    /// CoreText cascade on every rebuild.
    pub fn resolve(&mut self, c: char, style: Style) -> Option<Resolved> {
        self.ensure_style(style);
        // Fast path: printable ASCII in a table indexed by subtraction.
        if let Some(offset) = ascii_offset(c) {
            return self.ascii[style.index()][offset].found();
        }
        if let Some(&hit) = self.other.get(&(c, style)) {
            return hit.found();
        }
        let resolved = self.resolve_uncached(c, style);
        self.other.insert((c, style), resolved);
        resolved.found()
    }

    fn resolve_uncached(&mut self, c: char, style: Style) -> Resolved {
        // The requested face first, then the regular face of the same family: a bold
        // face often has narrower coverage, and the upright glyph beats a blank.
        for candidate in [style.index(), Style::Regular.index()] {
            if let Some(glyph) = self.faces[candidate]
                .get()
                .expect("resolution opens the requested style first")
                .glyph(c)
            {
                return Resolved {
                    font: candidate as FontId,
                    glyph,
                };
            }
        }

        self.open_fallback(c)
    }

    /// Walks the system cascade for the first font that actually has `c`, and adopts it.
    ///
    /// Explicitly rather than through `CTFontCreateForString`: that call answers
    /// `.LastResort` for anything outside the primary family, so CJK, emoji and an
    /// unassigned codepoint all come back as the same placeholder box. Walking the list
    /// and testing coverage per candidate is what distinguishes them, and it leaves
    /// `.LastResort` where it belongs — after every real candidate has declined.
    fn open_fallback(&mut self, c: char) -> Resolved {
        // The named colour face ahead of the cascade, for the codepoints that are emoji
        // by default. Reached only after the family has already declined `c`, so it costs
        // one `CTFont` open per set and only in a session that shows a supplementary
        // character at all.
        if u32::from(c) >= EMOJI_PRESENTATION_FLOOR
            && let Some(found) = self.resolve_in_emoji_face(c)
        {
            return found;
        }

        self.ensure_cascade();
        let mut last_resort = None;
        let cascade_len = self.cascade.as_ref().map_or(0, |cascade| cascade.len()) as usize;
        for index in 0..cascade_len {
            let Some(font) = self.cascade_font(index) else {
                continue;
            };
            let Some(glyph) = self.fallback[font].glyph(c) else {
                continue;
            };
            let id = (STYLES + font) as FontId;
            if self.fallback[font].family() == LAST_RESORT {
                last_resort = Some(Resolved { font: id, glyph });
                continue;
            }
            return Resolved { font: id, glyph };
        }
        // A box beats a blank: the user can see that something is there.
        last_resort.unwrap_or(Resolved::MISSING)
    }

    /// `c` drawn from the named colour emoji face, if this machine has one and it covers
    /// the character.
    ///
    /// Public because a variation selector is an explicit request for emoji presentation
    /// and the caller that sees the marks is the atlas, not this set: `⚠\u{FE0F}` has a
    /// perfectly good monochrome glyph in the text family, and [`Self::resolve`] will
    /// return it — correctly, for a bare `⚠`. Promoting it is the mark's business.
    pub fn resolve_in_emoji_face(&mut self, c: char) -> Option<Resolved> {
        let font = self.emoji_face()?;
        let glyph = self.font(font).glyph(c)?;
        Some(Resolved { font, glyph })
    }

    /// The named colour face, opened at most once per set and remembered either way.
    fn emoji_face(&mut self) -> Option<FontId> {
        if let Some(found) = self.emoji {
            return found;
        }
        // A cascade walk may already have opened it; two `CTFont`s for one family would
        // be pure waste.
        let existing = self
            .fallback
            .iter()
            .position(|font| font.family() == EMOJI_FAMILY);
        let grid_height = self.primary().cell_height();
        let found = match existing {
            Some(slot) => {
                // A text-style cascade walk can have opened Apple Color Emoji before a
                // later VS16 asks for emoji presentation. Retrofit that cached slot too;
                // otherwise lookup order decides whether the very same emoji is fitted.
                let cached_size = self.fallback[slot].size();
                let authored = self.fallback[slot].ascent()
                    + self.fallback[slot].descent()
                    + self.fallback[slot].leading();
                if authored > grid_height
                    && authored > 0.0
                    && let Ok(font) = Font::with_family(
                        EMOJI_FAMILY,
                        cached_size * grid_height / authored,
                        self.scale,
                    )
                    && font.is_colour()
                {
                    self.fallback[slot] = font;
                }
                Some((STYLES + slot) as FontId)
            }
            None => Font::with_family(EMOJI_FAMILY, self.size, self.scale)
                .ok()
                .filter(Font::is_colour)
                .and_then(|font| {
                    // Ghostty constrains colour glyphs to the primary grid cell instead
                    // of letting Apple Color Emoji's own em square dictate their size.
                    // Open the fallback at a smaller point size only when its authored
                    // line box is taller; keeping the CTFont at the fitted size lets
                    // CoreText choose and rasterize the right bitmap strike directly.
                    let authored = font.ascent() + font.descent() + font.leading();
                    if authored <= grid_height || authored <= 0.0 {
                        return Some(font);
                    }
                    let fitted_size = self.size * grid_height / authored;
                    Font::with_family(EMOJI_FAMILY, fitted_size, self.scale)
                        .ok()
                        .filter(Font::is_colour)
                })
                .map(|font| {
                    self.fallback.push(font);
                    (STYLES + self.fallback.len() - 1) as FontId
                }),
        };
        self.emoji = Some(found);
        found
    }

    /// The cascade entry at `index`, instantiated on first use.
    ///
    /// The list has dozens of descriptors and opening them all at startup would cost
    /// more than the whole atlas. Returns its position in `fallback`.
    fn cascade_font(&mut self, index: usize) -> Option<usize> {
        if let Some(slot) = self.cascade_open[index] {
            return Some(usize::from(slot));
        }
        let descriptor = self.cascade.as_ref()?.get(index as isize)?;
        let font = Font::from_variant(
            new_from_descriptor(&descriptor, self.size),
            self.size,
            self.scale,
        );
        self.fallback.push(font);
        let slot = self.fallback.len() - 1;
        self.cascade_open[index] = Some(slot as u16);
        Some(slot)
    }
}

#[inline]
fn ascii_offset(c: char) -> Option<usize> {
    let b = u32::from(c);
    (u32::from(ASCII_FIRST)..=u32::from(ASCII_LAST))
        .contains(&b)
        .then(|| (b - u32::from(ASCII_FIRST)) as usize)
}

/// The family's face for `style`, or the regular face when the family has no such cut.
fn styled_face(regular: &Font, style: Style, size: f64, scale: f64) -> Font {
    debug_assert!(style != Style::Regular);
    let traits = style.traits();
    let mask = kCTFontBoldTrait | kCTFontItalicTrait;
    match regular.ct().clone_with_symbolic_traits(traits, mask) {
        Some(ct) => Font::from_variant(ct, size, scale),
        None => Font::from_variant(regular.ct().clone(), size, scale),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::raster::Rasterizer;

    fn ink(font: &Font, c: char) -> u32 {
        let glyph = font.glyph(c).expect("the face must map the character");
        let raster = Rasterizer::new()
            .rasterize(font, glyph, 0)
            .expect("the glyph must rasterize");
        raster.coverage.iter().map(|&v| u32::from(v)).sum()
    }

    #[test]
    fn an_initialized_empty_cascade_is_not_discovered_again() {
        let mut set = FontSet::new(14.0, 2.0).unwrap();
        set.cascade = Some(CFArray::from_CFTypes(&[]));

        set.ensure_cascade();

        assert!(set.cascade.as_ref().is_some_and(CFArray::is_empty));
    }

    /// The design wants weight 600 for every pill label and keycap.
    /// `Style` has no weight axis and `STYLES = 4` is baked into fallback `FontId`
    /// arithmetic, so the UI face asks CoreText for the cut directly instead of becoming
    /// a fifth style.
    ///
    /// Asserted on ink rather than on a name: a descriptor whose family does not match
    /// resolves to Helvetica *silently*, and a name assertion would not catch a face
    /// that resolved but came back at the wrong weight.
    #[test]
    fn a_weighted_set_gets_a_genuinely_heavier_face() {
        let regular = FontSet::new(15.0, 2.0).unwrap();
        let semibold = FontSet::new_weighted(15.0, 2.0, 0.3).unwrap();

        assert_eq!(
            semibold.primary().family(),
            regular.primary().family(),
            "the weighted face must stay in the family — a mismatch resolves to \
             Helvetica without erroring"
        );
        let light = ink(regular.primary(), 'M');
        let heavy = ink(semibold.primary(), 'M');
        assert!(
            heavy > light,
            "weight 600 must ink more than regular: {heavy} vs {light}"
        );
    }

    /// The probe that settled the design: the family is monospaced across cuts, which is
    /// what makes `textWidth = n × advance` exact for a semibold pill label.
    #[test]
    fn weight_does_not_change_the_advance() {
        let regular = FontSet::new(10.0, 2.0).unwrap();
        let semibold = FontSet::new_weighted(10.0, 2.0, 0.3).unwrap();
        let a = regular.primary().text_width("queued");
        let b = semibold.primary().text_width("queued");
        assert!(
            (a - b).abs() < 1e-9,
            "a semibold label must measure the same as regular: {a} vs {b}"
        );
    }

    fn set() -> FontSet {
        FontSet::new(15.0, 2.0).expect("no usable monospace font on this system")
    }

    #[test]
    fn styles_name_the_four_faces() {
        assert_eq!(Style::new(false, false), Style::Regular);
        assert_eq!(Style::new(true, false), Style::Bold);
        assert_eq!(Style::new(false, true), Style::Italic);
        assert_eq!(Style::new(true, true), Style::BoldItalic);
        assert_eq!(Style::ALL.len(), STYLES);
    }

    #[test]
    fn construction_opens_only_the_regular_face() {
        let s = set();
        assert_eq!(s.len(), 1);
        assert!(s.faces[Style::Regular.index()].get().is_some());
        assert!(
            Style::ALL[1..]
                .iter()
                .all(|style| s.faces[style.index()].get().is_none())
        );
        assert!(s.cascade.is_none());
    }

    #[test]
    fn a_styled_ascii_glyph_opens_only_its_requested_face() {
        let mut s = set();
        let resolved = s.resolve('M', Style::Bold).expect("bold ASCII glyph");
        assert_eq!(resolved.font, Style::Bold.index() as FontId);
        assert_eq!(s.len(), 2);
        assert!(s.faces[Style::Bold.index()].get().is_some());
        assert!(s.faces[Style::Italic.index()].get().is_none());
        assert!(s.faces[Style::BoldItalic.index()].get().is_none());
    }

    #[test]
    fn opening_a_style_by_id_does_not_leave_its_ascii_table_empty() {
        let mut s = set();
        let _ = s.font(Style::Bold.index() as FontId);

        let resolved = s.resolve('M', Style::Bold).expect("bold ASCII glyph");

        assert_eq!(resolved.font, Style::Bold.index() as FontId);
        assert_ne!(
            s.ascii[Style::Bold.index()][ascii_offset('M').unwrap()],
            Resolved::MISSING
        );
    }

    #[test]
    fn the_system_cascade_is_lazy() {
        let mut s = set();
        assert!(s.cascade.is_none());
        s.ensure_cascade();
        assert!(
            s.cascade
                .as_ref()
                .is_some_and(|cascade| !cascade.is_empty())
        );
    }

    #[test]
    fn ascii_resolves_in_every_style() {
        let mut s = set();
        for style in Style::ALL {
            for c in [' ', 'a', 'M', '~', '0'] {
                assert!(s.resolve(c, style).is_some(), "{c:?} missing in {style:?}");
            }
        }
    }

    /// The grid's column width must not depend on which script is on screen.
    #[test]
    fn the_cell_comes_from_the_regular_face_only() {
        let mut s = set();
        let cell = (s.primary().cell_width(), s.primary().cell_height());
        // Force a fallback face to open.
        s.resolve('中', Style::Regular);
        assert_eq!(
            (s.primary().cell_width(), s.primary().cell_height()),
            cell,
            "opening a fallback font moved the grid"
        );
    }

    /// Glyph ids are per-font. Two fonts resolving the same id must be distinguishable,
    /// or the atlas hands back one font's picture for the other's character.
    #[test]
    fn a_fallback_character_reports_a_different_font_than_ascii() {
        let mut s = set();
        let Some(cjk) = s.resolve('中', Style::Regular) else {
            eprintln!("no CJK font on this system; skipping");
            return;
        };
        let ascii = s.resolve('M', Style::Regular).unwrap();
        assert_ne!(
            cjk.font, ascii.font,
            "a fallback glyph claimed the primary font's id"
        );
        assert!(cjk.glyph != 0);
    }

    #[test]
    fn a_second_character_from_the_same_script_reuses_the_open_fallback() {
        let mut s = set();
        let Some(a) = s.resolve('中', Style::Regular) else {
            eprintln!("no CJK font; skipping");
            return;
        };
        let before = s.len();
        let b = s
            .resolve('文', Style::Regular)
            .expect("second CJK character");
        assert_eq!(a.font, b.font);
        assert_eq!(s.len(), before, "opened a redundant fallback font");
    }

    #[test]
    fn a_character_no_font_has_resolves_to_nothing_and_stays_cached() {
        let mut s = set();
        // Plane 16 private use: assigned to no font by default.
        assert_eq!(s.resolve('\u{10FFFD}', Style::Regular), None);
        let opened = s.len();
        assert_eq!(s.resolve('\u{10FFFD}', Style::Regular), None);
        assert_eq!(s.len(), opened, "a miss re-entered the cascade");
    }

    #[test]
    fn an_astral_character_resolves_through_the_cascade() {
        let mut s = set();
        let Some(rocket) = s.resolve('🚀', Style::Regular) else {
            eprintln!("no emoji font; skipping");
            return;
        };
        assert!(rocket.glyph != 0);
        assert!(
            usize::from(rocket.font) >= STYLES,
            "emoji came from the monospace family, which does not have it"
        );
    }

    #[test]
    fn an_emoji_face_already_opened_by_the_cascade_is_still_fitted_to_the_grid() {
        let mut s = set();
        // Make the cached face unconditionally taller than the grid. Comparing two fonts
        // opened at the same point size was an accidental OS-metrics probe: on systems
        // where Apple Color Emoji already fits, this test returned without exercising the
        // retrofit branch and made the release gate incomplete.
        let raw_size = s.size * 4.0;
        let Ok(raw) = Font::with_family(EMOJI_FAMILY, raw_size, s.scale) else {
            eprintln!("no Apple Color Emoji font; skipping");
            return;
        };
        let raw_height = raw.ascent() + raw.descent() + raw.leading();
        let grid_height = s.primary().cell_height();
        assert!(
            raw_height > grid_height,
            "the deliberately oversized emoji face ({raw_height}) still fits the grid ({grid_height})"
        );
        s.fallback.push(raw);
        let slot = s.fallback.len() - 1;

        let id = s.emoji_face().expect("cached emoji face disappeared");
        assert_eq!(usize::from(id), STYLES + slot);
        let fitted = s.font(id);
        assert!(
            fitted.ascent() + fitted.descent() + fitted.leading() <= grid_height + 0.01,
            "cached emoji face remained taller than the primary grid"
        );
        assert!(
            fitted.size() < raw_size,
            "cached emoji face was not resized"
        );
    }

    #[test]
    fn every_style_index_addresses_a_real_face() {
        let s = set();
        for style in Style::ALL {
            let font = s.font(style.index() as FontId);
            assert!(font.cell_height() > 0.0);
        }
        assert_eq!(s.len(), STYLES);
    }
}
