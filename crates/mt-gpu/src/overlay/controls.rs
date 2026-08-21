//! The overlay's drawing vocabulary: the scrim, the panel, and the design's chip —
//! the one control Palette and Find still draw over a session.
//!
//! The design's other five controls (toggle, slider, stepper, dropdown, card) moved with the
//! settings screen to `mt-shell::settings_ui`'s AppKit views on 2026-08-12; this file
//! keeps only what still draws here, plus the type-scale and ink/wash/tier tokens that
//! module re-exports so its window and this one read one ladder. An overlay surface lays
//! out rects and calls these; it never emits a `ShapeInstance` of its own.

use crate::elements::kit::{Kit, Rect, Role, design_alpha, with_alpha};

/// A real half point, one device pixel at 2×.
pub const HAIRLINE_PT: f64 = 0.5;
/// The design's chip corner, and the dense variant the terminal rows use.
pub const CHIP_RADIUS_PT: f64 = 7.0;
pub const CHIP_RADIUS_DENSE_PT: f64 = 5.0;
/// Chip padding: 5 / 10 at the full size, 4 / 9 dense. Gap 5 either way.
pub const CHIP_PAD_Y_PT: f64 = 6.0;
pub const CHIP_PAD_X_PT: f64 = 10.0;
pub const CHIP_PAD_Y_DENSE_PT: f64 = 3.0;
pub const CHIP_PAD_X_DENSE_PT: f64 = 6.0;
pub const CHIP_GAP_PT: f64 = 6.0;

/// Row and label type, points, as the reference sets them.
pub const LABEL_PT: f64 = 11.0;
pub const SUBLABEL_PT: f64 = 9.5;
pub const EYEBROW_PT: f64 = 8.5;
pub const TITLE_PT: f64 = 11.5;
/// The eyebrow's factual note, the titlebar's and the footer's runs.
pub const NOTE_PT: f64 = 10.0;
pub const VALUE_PT: f64 = 11.0;
/// §2's eyebrow tracking.
pub const EYEBROW_TRACKING_EM: f64 = 0.14;
/// CoreText's normalized weight for the family's Medium — §2's "500".
pub const WEIGHT_MEDIUM: f64 = 0.23;
pub const WEIGHT_REGULAR: f64 = 0.0;

/// The design's text tiers, as fractions of the role they descend from.
///
/// The four semantic text steps used by chrome. `text_tier` resolves these shares to
/// each theme's opaque oklab-derived `f*`/`d*` token; the numbers are identifiers as
/// well as the normative mix shares from `tokens.json`.
pub mod tier {
    /// `--f2`: a row label's value, a slider's number.
    pub const STRONG: f32 = 0.82;
    /// `--f3`: an inactive chip's label.
    pub const SECONDARY: f32 = 0.62;
    /// `--d2`: a section eyebrow, sub-label, and factual metadata.
    pub const METADATA: f32 = 0.86;
    /// `--d4`: decorative and de-emphasised copy.
    pub const FAINT: f32 = 0.52;
}

/// The dim over the session.
///
/// One full-screen quad, **not** a pause: the session keeps rendering underneath, so a
/// running command's spinner keeps spinning through it.
pub fn scrim(kit: &mut Kit, viewport: [f64; 2], opacity: f64) {
    kit.panel(
        Rect {
            x: 0.0,
            y: 0.0,
            w: viewport[0],
            h: viewport[1],
        },
        0.0,
        with_alpha(0x0404_07ff, (0.50 * opacity) as f32),
        0,
        0.0,
    );
}

/// The design's modal shadow, current as of the design handoff's
/// 2026-08-12 re-share: `0 40px 90px -24px rgba(0,0,0,.95)`. (An older `0 24px 54px
/// -18px` was cited here before the spec moved ahead of the code — see
/// `metalterm-design-handoff` on re-reading the governing file rather than a comment's
/// section number.)
// Far short of the token's literal 40pt: at this blur radius that offset pushed the
// shadow well clear of the panel, reading as a second shape below it rather than a
// cast shadow. Tuned by eye, not copied.
const SHADOW_OFFSET_Y_PT: f64 = 10.0;
// Narrower than the token's literal 90pt: `smoothstep`'s falloff has no gaussian
// rolloff at its own edge (see SHADOW_ALPHA below), so the same blur radius reaches
// much farther out here than in the spec's own renderer. Tuned by eye, not copied.
const SHADOW_BLUR_PT: f64 = 48.0;
const SHADOW_SPREAD_PT: f64 = -24.0;
// The token's own .95 is a true gaussian's *source* alpha, not what a viewer sees: a
// real blur's edge sits at half that, because half the kernel samples land outside the
// shape. `smoothstep`'s edge has no such rolloff — full alpha right at d=0 — so the
// literal token number reads far darker here than in the spec's own renderer. Tuned by
// eye against that difference rather than copied.
const SHADOW_ALPHA: f64 = 0.22;
/// `scrim`'s 50%-black backdrop already darkens everything
/// behind a modal panel before this shadow adds anything of its own — the same marginal
/// alpha reads much fainter laid over that than over Find's untouched background, which
/// has no scrim at all. Tuned by eye against a Palette screenshot, not derived.
const SHADOW_ALPHA_SCRIMMED: f64 = 0.5;

/// The panel itself: fill, hairline border, and the modal shadow behind it.
///
/// One [`Kit::shadow`] draw stands in for a real gaussian, which would need a
/// separable blur over an offscreen target — three passes and a texture for a
/// decoration. This reuses the same rounded-box SDF `panel` already anti-aliases with,
/// just fading it over its own blur radius instead of one pixel, so it reads as a
/// continuous falloff rather than a stack of hard-edged rings — and it is one instance
/// where there used to be three.
///
/// `scrimmed` is whether the caller already drew [`scrim`] behind this panel — Find
/// never does (§7), the palette and settings always do (§2) — and picks which of the
/// two alphas above the shadow blends at.
pub fn panel(kit: &mut Kit, rect: Rect, radius_pt: f64, opacity: f64, scale: f64, scrimmed: bool) {
    let theme = *kit.theme();
    let radius = radius_pt * scale;
    let shadow_alpha = if scrimmed {
        SHADOW_ALPHA_SCRIMMED
    } else {
        SHADOW_ALPHA
    };

    // CSS shadow semantics: shrink the box by `spread` on every side (negative spread
    // shrinks), then offset it. `spread` is negative here, so `rect.? - spread` grows
    // outward exactly as it did for the old layered rings' positive spreads.
    let spread = SHADOW_SPREAD_PT * scale;
    kit.shadow(
        Rect {
            x: rect.x - spread,
            y: rect.y - spread + SHADOW_OFFSET_Y_PT * scale,
            w: rect.w + 2.0 * spread,
            h: rect.h + 2.0 * spread,
        },
        (radius + spread).max(0.0),
        SHADOW_BLUR_PT * scale,
        with_alpha(0x0000_0000, (shadow_alpha * opacity) as f32),
    );

    kit.panel(
        rect,
        radius,
        with_alpha(theme.modal(), opacity as f32),
        with_alpha(theme.line2(), opacity as f32),
        HAIRLINE_PT * kit.metrics().device_scale,
    );
}

/// A 1 px rule, for the border under a query row or between two sections.
pub fn rule(kit: &mut Kit, x: f64, y: f64, w: f64, alpha: f32) {
    let line = kit.theme().line();
    kit.panel(
        Rect {
            x,
            y: y.round(),
            w,
            h: (HAIRLINE_PT * kit.metrics().device_scale).max(1.0),
        },
        0.0,
        with_alpha(line, alpha),
        0,
        0.0,
    );
}

/// **Control 1 — chip.** One chip of a mutually-exclusive row. Returns its width.
///
/// §4: 2–7 short named modes, the first of which is always a real, tested `Off`. Two
/// sizes, exactly as §4 states: 5 / 10 at radius 7, and 4 / 9 at radius 6 in a dense row.
#[allow(clippy::too_many_arguments)]
pub fn chip(
    kit: &mut Kit,
    label: &str,
    x: f64,
    y: f64,
    active: bool,
    dense: bool,
    scale: f64,
    opacity: f64,
) -> Rect {
    let (pad_x, pad_y, radius) = if dense {
        (
            CHIP_PAD_X_DENSE_PT,
            CHIP_PAD_Y_DENSE_PT,
            CHIP_RADIUS_DENSE_PT,
        )
    } else {
        (CHIP_PAD_X_PT, CHIP_PAD_Y_PT, CHIP_RADIUS_PT)
    };
    // The active chip is set in Medium, so its box is measured in Medium too — a chip
    // that changed width when it was picked would shuffle the whole row.
    let weight = if active {
        WEIGHT_MEDIUM
    } else {
        WEIGHT_REGULAR
    };
    let label_w = kit.text_width(label, VALUE_PT, weight);
    let (baseline, line) = kit.text_metrics(VALUE_PT, weight);
    let rect = Rect {
        x,
        y: y - (line + 2.0 * pad_y * scale) / 2.0,
        w: label_w + 2.0 * pad_x * scale,
        h: line + 2.0 * pad_y * scale,
    };
    let theme = *kit.theme();
    let (fill, ink_colour) = if active && dense {
        (
            with_alpha(theme.selection_a(), opacity as f32),
            ink(kit, Role::Link, 1.0, opacity),
        )
    } else if active {
        (
            with_alpha(theme.accent_surface(), opacity as f32),
            ink(kit, Role::Link, 1.0, opacity),
        )
    } else if dense {
        (
            with_alpha(theme.bg1(), opacity as f32),
            with_alpha(theme.d2(), opacity as f32),
        )
    } else {
        (
            with_alpha(theme.bg_up(), opacity as f32),
            text_tier(kit, Role::Fg, tier::SECONDARY, opacity),
        )
    };
    kit.panel(rect, radius * scale, fill, 0, 0.0);
    kit.text(
        label,
        [x + pad_x * scale, rect.y + pad_y * scale + baseline],
        VALUE_PT,
        weight,
        ink_colour,
    );
    rect
}

/// A section or group eyebrow: 8.5 pt / 500, tracked `.14em`, dim.
pub fn eyebrow(kit: &mut Kit, text: &str, x: f64, baseline: f64, opacity: f64) -> f64 {
    let ink = text_tier(kit, Role::Dim, tier::METADATA, opacity);
    kit.text_tracked(
        text,
        [x, baseline],
        EYEBROW_PT,
        WEIGHT_MEDIUM,
        ink,
        EYEBROW_TRACKING_EM,
    )
}

/// Role ink at an alpha, faded by the panel's opacity in one place rather than at forty
/// call sites.
#[inline]
pub fn ink(kit: &Kit, role: Role, alpha: f32, opacity: f64) -> u32 {
    with_alpha(role.color(kit.theme()), alpha * opacity as f32)
}

/// A translucent **fill**, with the design's alpha read as the colour it produces rather
/// than as a blend factor (`Kit::design_alpha`).
///
/// Every `rgba()` in the reference was authored in a browser, which composites in sRGB
/// space; this renderer composites in linear space. Used straight, the numbers come out
/// roughly twice as strong.
#[inline]
pub fn wash(kit: &Kit, role: Role, alpha: f32, opacity: f64) -> u32 {
    let colour = role.color(kit.theme());
    let converted = design_alpha(colour, kit.theme().bg, alpha);
    with_alpha(colour, converted * opacity as f32)
}

/// One of the design's text tiers, as a step down from the role it descends from.
///
/// A tier is an opaque colour in the reference, so it converts like any other design
/// value: the step is an sRGB-space fraction and `design_alpha` turns it into the one
/// that lands on the same pixel here.
#[inline]
pub fn text_tier(kit: &Kit, role: Role, tier: f32, opacity: f64) -> u32 {
    let theme = kit.theme();
    let colour = match (role, tier) {
        (Role::Fg, tier::STRONG) => theme.f2(),
        (Role::Fg, tier::SECONDARY) => theme.f3(),
        (Role::Fg, tier::FAINT) => theme.f4(),
        (Role::Dim, tier::METADATA) => theme.d2(),
        (Role::Dim, tier::FAINT) => theme.d4(),
        _ if tier >= 1.0 => role.color(theme),
        _ => return wash(kit, role, tier, opacity),
    };
    with_alpha(colour, opacity as f32)
}
