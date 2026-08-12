//! `Theme` as AppKit sees it.
//!
//! `THEMES.md` §1 forbids colour literals, so every colour here is read from the theme and
//! nothing is cached across a change: the screen holds one [`Palette`] and builds a new one
//! when the theme moves.

use objc2::Message;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSFont};
use objc2_foundation::NSString;

use mt_core::Theme;

pub(crate) struct Palette {
    pub bg: Retained<NSColor>,
    pub bg_up: Retained<NSColor>,
    pub fg: Retained<NSColor>,
    pub dim: Retained<NSColor>,
    pub accent: Retained<NSColor>,
    pub line: Retained<NSColor>,
    pub line2: Retained<NSColor>,
}

/// A packed `0xRRGGBBAA` as an `NSColor`.
///
/// Explicitly sRGB rather than `deviceRGB`: the Metal path tags its drawable sRGB for the
/// same reason (RENDERER §1), and a colour read in the display's native space is a
/// different colour on a P3 panel than on a sRGB one.
fn colour(packed: u32) -> Retained<NSColor> {
    let channel = |shift: u32| f64::from((packed >> shift) & 0xFF) / 255.0;
    let alpha = f64::from(packed & 0xFF) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(24), channel(16), channel(8), alpha)
}

/// One packed colour, for a swatch. The cards need colours the palette does not name.
#[must_use]
pub(crate) fn swatch_colour(packed: u32) -> Retained<NSColor> {
    colour(packed)
}

impl Palette {
    #[must_use]
    pub fn for_theme(theme: &Theme) -> Self {
        Self {
            bg: colour(theme.bg),
            bg_up: colour(theme.bg_up()),
            fg: colour(theme.fg),
            dim: colour(theme.d3()),
            accent: colour(theme.accent),
            line: colour(theme.line()),
            line2: colour(theme.line2()),
        }
    }

    /// `THEMES.md` §2's text tiers, as a fraction of `fg`.
    ///
    /// The Metal screen holds the measured fractions in `overlay::controls::tier` and steps
    /// them down the same way; these are the same numbers reached through alpha, which is
    /// what an `NSColor` over a known background composites to.
    #[must_use]
    pub fn tier(&self, fraction: f64) -> Retained<NSColor> {
        self.fg.colorWithAlphaComponent(fraction)
    }

    /// Two colours blended, for a control mid-transition.
    #[must_use]
    pub fn mix(from: &NSColor, to: &NSColor, t: f64) -> Retained<NSColor> {
        from.blendedColorWithFraction_ofColor(t.clamp(0.0, 1.0), to)
            // `blendedColorWithFraction:` returns nil when the two are in colour spaces it
            // cannot convert between. Ours are both sRGB, so this is the unreachable arm.
            .unwrap_or_else(|| to.retain())
    }

    /// A colour at a fraction of its own alpha, for washes and fills.
    #[must_use]
    pub fn wash(colour: &NSColor, fraction: f64) -> Retained<NSColor> {
        colour.colorWithAlphaComponent(fraction)
    }
}

/// §2's type scale and the design face.
pub(crate) mod fonts {
    use super::{NSFont, NSString, Retained};

    /// Points, read off the design: `400 11.5px` for a label, `400 9.5px` for its
    /// sub-label, `500 8.5px` for a group's eyebrow, `400 10px` for the note beside it,
    /// and `400 11px` in every control.
    pub const LABEL_PT: f64 = 11.5;
    pub const SUBLABEL_PT: f64 = 9.5;
    pub const EYEBROW_PT: f64 = 8.5;
    pub const EYEBROW_NOTE_PT: f64 = 10.0;
    pub const VALUE_PT: f64 = 11.0;

    /// Every size above, multiplied.
    ///
    /// The design's numbers are a browser's at 1×, and read small on a real display —
    /// asked for directly: "at UI scale 1, the text should look like it does at 1.15".
    /// Applied to the type only, so the chips and toggles keep the geometry §4 draws;
    /// a chip is text plus padding, so it grows with its label anyway.
    pub const TEXT_SCALE: f64 = 1.15;

    /// The design face, falling back exactly the way the atlas does.
    ///
    /// One chain, not two: a settings screen in Menlo while the grid is in JetBrains Mono
    /// is two different applications in one window.
    #[must_use]
    pub fn body(size: f64) -> Retained<NSFont> {
        let size = super::super::sc(size) * TEXT_SCALE;
        for family in mt_atlas::font::FALLBACK_CHAIN {
            let name = NSString::from_str(family);
            if let Some(font) = NSFont::fontWithName_size(&name, size) {
                return font;
            }
        }
        // Only if the machine has none of the four. Weight 0.0 is `NSFontWeightRegular`.
        NSFont::monospacedSystemFontOfSize_weight(size, 0.0)
    }

    /// The medium cut, for labels and the selected chip.
    #[must_use]
    pub fn medium(size: f64) -> Retained<NSFont> {
        let size = super::super::sc(size) * TEXT_SCALE;
        for family in mt_atlas::font::FALLBACK_CHAIN {
            let name = NSString::from_str(&format!("{family}-Medium"));
            if let Some(font) = NSFont::fontWithName_size(&name, size) {
                return font;
            }
        }
        // Already scaled by the call above; do not scale twice.
        for family in mt_atlas::font::FALLBACK_CHAIN {
            let name = NSString::from_str(family);
            if let Some(font) = NSFont::fontWithName_size(&name, size) {
                return font;
            }
        }
        NSFont::monospacedSystemFontOfSize_weight(size, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The design font, from the same chain the atlas uses.
    #[test]
    fn the_body_font_comes_from_the_design_chain() {
        let font = fonts::body(fonts::LABEL_PT);
        let family = font
            .familyName()
            .expect("the font has no family")
            .to_string();
        let norm = |s: &str| s.replace(' ', "").to_lowercase();
        assert!(
            mt_atlas::font::FALLBACK_CHAIN
                .iter()
                .any(|name| norm(&family).starts_with(&norm(name))),
            "settings drew in {family}, which is not in the design's chain"
        );
    }

    /// Every colour comes out of the theme unchanged.
    ///
    /// Asserted against the theme's own bytes rather than by comparing two themes: the
    /// first attempt did that and passed nothing, because the shipped default and Ember
    /// happen to share an accent. This checks the thing that actually matters — that the
    /// bridge moves the numbers rather than inventing them.
    #[test]
    fn the_palette_is_the_theme_s_own_numbers() {
        let bytes = |packed: u32| {
            [
                (packed >> 24) as u8,
                (packed >> 16) as u8,
                (packed >> 8) as u8,
            ]
        };
        let components = |c: &NSColor| {
            [
                (c.redComponent() * 255.0).round() as u8,
                (c.greenComponent() * 255.0).round() as u8,
                (c.blueComponent() * 255.0).round() as u8,
            ]
        };
        for theme in mt_core::THEMES {
            let p = Palette::for_theme(&theme);
            assert_eq!(components(&p.bg), bytes(theme.bg), "{} bg", theme.key);
            assert_eq!(components(&p.fg), bytes(theme.fg), "{} fg", theme.key);
            assert_eq!(
                components(&p.accent),
                bytes(theme.accent),
                "{} accent",
                theme.key
            );
        }
    }
}
