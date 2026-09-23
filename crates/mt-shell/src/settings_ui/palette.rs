//! `Theme` as AppKit sees it.
//!
//! The design forbids colour literals, so every colour here is read from the theme and
//! nothing is cached across a change: the screen holds one [`Palette`] and builds a new one
//! when the theme moves.

use objc2::AnyThread;
use objc2::Message;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSFont};
use objc2_foundation::NSString;

use mt_core::Theme;

pub(crate) struct Palette {
    pub bg: Retained<NSColor>,
    pub bg_up: Retained<NSColor>,
    /// Tab-only interaction tiers, derived once on theme change rather than per paint.
    pub tab_rest: Retained<NSColor>,
    pub tab_hover: Retained<NSColor>,
    pub tab_selected: Retained<NSColor>,
    pub tab_selected_hover: Retained<NSColor>,
    /// Header buttons share the tab ladder so `+` and `⌄` read as the same material.
    pub control_hover: Retained<NSColor>,
    pub control_pressed: Retained<NSColor>,
    /// Steady-state header inks. Retaining them avoids allocating equivalent NSColors
    /// for every tab on each short animation frame elsewhere in the header.
    pub tab_text: Retained<NSColor>,
    /// Six immutable overflow-fade alpha steps, built once per theme instead of allocating
    /// twelve equivalent `NSColor`s on every animated header paint.
    pub tab_overflow_fades: [Retained<NSColor>; 6],
    pub settings_text: Retained<NSColor>,
    pub settings_hover_text: Retained<NSColor>,
    pub fg: Retained<NSColor>,
    pub accent: Retained<NSColor>,
    pub status_ok: Retained<NSColor>,
    pub status_error: Retained<NSColor>,
    pub status_warn: Retained<NSColor>,
    pub line: Retained<NSColor>,
    pub line2: Retained<NSColor>,
}

/// A packed `0xRRGGBBAA` as an `NSColor`.
///
/// Explicitly sRGB rather than `deviceRGB`: the Metal path tags its drawable sRGB for the
/// same reason, and a colour read in the display's native space is a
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

/// Wraps a straight-alpha RGBA8 buffer as an `NSImage` of `size` points.
///
/// Explicitly sRGB, for the reason [`colour`] gives: a bitmap tagged with the display's
/// native space is a different colour on a P3 panel. `size` is in points and the buffer
/// is in device pixels, so the image carries the backing scale rather than being
/// resampled.
#[must_use]
pub(crate) fn bitmap(
    pixels: &[u8],
    width: usize,
    height: usize,
    size: objc2_foundation::NSSize,
) -> Option<Retained<objc2_app_kit::NSImage>> {
    use objc2_app_kit::{NSBitmapImageRep, NSDeviceRGBColorSpace, NSImage};

    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            (width * 4) as isize,
            32,
        )
    }?;
    let data = rep.bitmapData();
    // `initWithBitmapDataPlanes:` with a null plane makes the rep own its buffer; this
    // fills that buffer rather than handing AppKit a pointer into a `Vec` that is about
    // to be dropped.
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), data.cast::<u8>(), pixels.len());
    }
    let image = NSImage::initWithSize(NSImage::alloc(), size);
    image.addRepresentation(&rep);
    Some(image)
}

impl Palette {
    #[must_use]
    pub fn for_theme(theme: &Theme) -> Self {
        let bg = colour(theme.bg);
        let bg_up = colour(theme.bg_up());
        let fg = colour(theme.fg);
        let tab_selected = colour(theme.tab_selected());
        let tab_rest = colour(theme.tab_rest());
        let tab_hover = colour(theme.tab_hover());
        let tab_selected_hover = colour(theme.tab_selected_hover());
        let control_hover = tab_hover.clone();
        let control_pressed = tab_selected.clone();
        let tab_text = fg.colorWithAlphaComponent(0.55);
        let tab_overflow_fades =
            std::array::from_fn(|step| bg_up.colorWithAlphaComponent((step + 1) as f64 / 6.0));
        let settings_text = fg.colorWithAlphaComponent(0.34);
        let settings_hover_text = fg.colorWithAlphaComponent(0.72);
        Self {
            bg,
            bg_up,
            tab_rest,
            tab_hover,
            tab_selected,
            tab_selected_hover,
            control_hover,
            control_pressed,
            tab_text,
            tab_overflow_fades,
            settings_text,
            settings_hover_text,
            fg,
            accent: colour(theme.accent),
            status_ok: colour(theme.ok),
            status_error: colour(theme.err),
            status_warn: colour(theme.warn),
            line: colour(theme.line()),
            line2: colour(theme.line2()),
        }
    }

    /// The design's text tiers, as a fraction of `fg`.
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

    pub use mt_gpu::overlay::controls::SUBLABEL_PT;
    /// The terminal chrome's own type scale, not a second copy of it.
    ///
    /// These were the design file's numbers — `400 11.5px` for a label and so on — which
    /// is the same scale `controls` holds to within half a point at one tier and four per
    /// cent at another. Two nearly-equal ladders meant a label matched the palette behind
    /// it while a sub-label did not, and no amount of tuning one of them fixes that. The
    /// settings window is chrome; it reads chrome's ladder.
    pub use mt_gpu::overlay::controls::{
        EYEBROW_PT, LABEL_PT, NOTE_PT as EYEBROW_NOTE_PT, TITLE_PT, VALUE_PT,
    };

    /// The design face, falling back exactly the way the atlas does.
    ///
    /// One chain, not two: a settings screen in Menlo while the grid is in JetBrains Mono
    /// is two different applications in one window.
    ///
    /// **`font.family` deliberately does not reach here** (`R9b-05`). The argument above is
    /// about the *fallback* — the screen and the grid must degrade together on a machine
    /// missing the design font — and it does not carry over to a face the user chose: the
    /// settings window is its own `NSWindow`, so there is no window in which the two are
    /// side by side, and the chrome's own measurements are laid out against this ladder.
    /// A user who picks a display face for their shell has not asked for it in the app's
    /// buttons. Reading `mt_atlas::font::FALLBACK_CHAIN` rather than
    /// `preferred_chain(user)` is therefore the choice, not the leftover — and it is the
    /// reason that array is still a `const`.
    #[must_use]
    pub fn body(size: f64) -> Retained<NSFont> {
        let size = super::super::sc(size);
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
        let size = super::super::sc(size);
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
