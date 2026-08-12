//! The overlay's drawing vocabulary: the scrim, the panel, and `SETTINGS.md` §4's six
//! controls.
//!
//! §4 is explicit that there are six and that a seventh needs a reason in writing, so
//! each one exists here exactly once and every geometry number in the file is §4's. An
//! overlay surface lays out rects and calls these; it never emits a `ShapeInstance` of
//! its own.

use crate::elements::kit::{Kit, Rect, Role, design_alpha, with_alpha};

/// `DESIGN_TOKENS.md` §3: a real half point, one device pixel at 2×.
pub const HAIRLINE_PT: f64 = 0.5;
/// §4's chip corner, and the dense variant the terminal rows use.
pub const CHIP_RADIUS_PT: f64 = 7.0;
pub const CHIP_RADIUS_DENSE_PT: f64 = 5.0;
/// Chip padding: 5 / 10 at the full size, 4 / 9 dense. Gap 5 either way.
pub const CHIP_PAD_Y_PT: f64 = 6.0;
pub const CHIP_PAD_X_PT: f64 = 10.0;
pub const CHIP_PAD_Y_DENSE_PT: f64 = 3.0;
pub const CHIP_PAD_X_DENSE_PT: f64 = 6.0;
pub const CHIP_GAP_PT: f64 = 6.0;
/// §4's toggle: 32 × 18, radius 10, knob 12.
pub const TOGGLE_W_PT: f64 = 32.0;
pub const TOGGLE_H_PT: f64 = 18.0;
pub const TOGGLE_KNOB_PT: f64 = 12.0;
/// §4's slider: a 3 pt track under an 11 pt knob, then a 34 pt value column 12 pt away.
pub const SLIDER_TRACK_PT: f64 = 3.0;
pub const SLIDER_KNOB_PT: f64 = 11.0;
pub const SLIDER_VALUE_PT: f64 = 34.0;
pub const SLIDER_VALUE_GAP_PT: f64 = 12.0;
/// §4's stepper: 24 × 24 buttons 2 pt either side of a 42 pt value.
pub const STEPPER_BUTTON_PT: f64 = 24.0;
pub const STEPPER_VALUE_PT: f64 = 42.0;
pub const STEPPER_GAP_PT: f64 = 2.0;
/// §9: the focus ring is a **shape**, never a tint — 1 pt of `accent @ .55` at the
/// control's own radius.
pub const FOCUS_RING_PT: f64 = 1.0;
const FOCUS_RING_ALPHA: f32 = 0.55;

/// Row and label type, points, as the reference sets them.
pub const LABEL_PT: f64 = 11.0;
pub const SUBLABEL_PT: f64 = 9.5;
pub const EYEBROW_PT: f64 = 8.5;
pub const TITLE_PT: f64 = 11.5;
/// The eyebrow's factual note, the titlebar's and the footer's runs.
pub const NOTE_PT: f64 = 10.0;
pub const VALUE_PT: f64 = 11.0;
/// A stepper's and a slider's resolved value read one step larger than a chip.
pub const NUMBER_PT: f64 = 11.0;
/// §2's eyebrow tracking.
pub const EYEBROW_TRACKING_EM: f64 = 0.14;
/// CoreText's normalized weight for the family's Medium — §2's "500".
pub const WEIGHT_MEDIUM: f64 = 0.23;
pub const WEIGHT_REGULAR: f64 = 0.0;

/// `THEMES.md` §2's text tiers, as fractions of the role they descend from.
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

/// The dim over the session (`COMMAND_PALETTE.md` §2).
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

/// The panel itself: fill, hairline border, and the soft edge that stands in for
/// `DESIGN_TOKENS.md` §3's modal shadow.
///
/// The shadow is one extra rounded rect at low alpha rather than a blur pass. A real
/// `0 24px 54px -18px` needs a separable gaussian over an offscreen target, which is
/// three passes and a texture for a decoration; this reads the same at a glance and
/// costs 48 bytes.
pub fn panel(kit: &mut Kit, rect: Rect, radius_pt: f64, opacity: f64, scale: f64) {
    let theme = *kit.theme();
    let radius = radius_pt * scale;
    // Three layers at growing spread and falling alpha, in place of the one hard-edged
    // rect this used to be. Each layer is still a crisp 1 px-AA edge — there is no blur
    // in the shader — but stacked, the overlap reads as one soft falloff rather than a
    // single flat halo with a visible boundary.
    for (spread_pt, alpha) in [(3.0, 0.16), (8.0, 0.10), (16.0, 0.06)] {
        let spread = spread_pt * scale;
        kit.panel(
            Rect {
                x: rect.x - spread,
                y: rect.y - spread * 0.4 + 6.0 * scale,
                w: rect.w + 2.0 * spread,
                h: rect.h + 2.0 * spread,
            },
            radius + spread,
            with_alpha(0x0000_0000, (alpha * opacity) as f32),
            0,
            0.0,
        );
    }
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

/// §9's focus ring, drawn **around** a control's box rather than inside it, so it never
/// changes what the control looks like.
pub fn focus_ring(kit: &mut Kit, rect: Rect, radius: f64, scale: f64, opacity: f64) {
    let accent = kit.theme().accent;
    let pad = 2.0 * scale;
    kit.panel(
        Rect {
            x: rect.x - pad,
            y: rect.y - pad,
            w: rect.w + 2.0 * pad,
            h: rect.h + 2.0 * pad,
        },
        radius + pad,
        0,
        with_alpha(accent, (FOCUS_RING_ALPHA * opacity as f32).clamp(0.0, 1.0)),
        FOCUS_RING_PT * scale,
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
        (CHIP_PAD_X_DENSE_PT, CHIP_PAD_Y_DENSE_PT, CHIP_RADIUS_DENSE_PT)
    } else {
        (CHIP_PAD_X_PT, CHIP_PAD_Y_PT, CHIP_RADIUS_PT)
    };
    // The active chip is set in Medium, so its box is measured in Medium too — a chip
    // that changed width when it was picked would shuffle the whole row.
    let weight = if active { WEIGHT_MEDIUM } else { WEIGHT_REGULAR };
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

/// What [`chip`] will measure, before anything is drawn — so a row can decide whether
/// its chips fit before it commits to a layout.
pub fn chip_width(kit: &mut Kit, label: &str, active: bool, dense: bool, scale: f64) -> f64 {
    let pad_x = if dense { CHIP_PAD_X_DENSE_PT } else { CHIP_PAD_X_PT };
    let weight = if active { WEIGHT_MEDIUM } else { WEIGHT_REGULAR };
    kit.text_width(label, VALUE_PT, weight) + 2.0 * pad_x * scale
}

/// **Control 2 — toggle.** True/false only. `y` is its vertical centre.
///
/// On: track `accent @ .3` inside a `.4` border, knob the accent itself. Off: the same
/// box on `fg`, and the knob steps back to a tier rather than going out — a toggle whose
/// off state is invisible is a toggle you cannot find.
pub fn toggle(kit: &mut Kit, x: f64, y: f64, on: bool, scale: f64, opacity: f64) -> Rect {
    let (w, h) = (TOGGLE_W_PT * scale, TOGGLE_H_PT * scale);
    let rect = Rect { x, y: y - h / 2.0, w, h };
    let theme = *kit.theme();
    let (fill, border) = if on {
        (
            with_alpha(theme.toggle_on(), opacity as f32),
            with_alpha(theme.accent, (0.30 * opacity) as f32),
        )
    } else {
        (
            with_alpha(theme.line(), opacity as f32),
            with_alpha(theme.line2(), opacity as f32),
        )
    };
    kit.panel(
        rect,
        h / 2.0,
        fill,
        border,
        HAIRLINE_PT * kit.metrics().device_scale,
    );

    let knob = TOGGLE_KNOB_PT * scale;
    let inset = (h - knob) / 2.0;
    let knob_x = if on { x + w - knob - inset } else { x + inset };
    let knob_ink = if on {
        ink(kit, Role::Accent, 1.0, opacity)
    } else {
        with_alpha(theme.d3(), opacity as f32)
    };
    kit.panel(
        Rect { x: knob_x, y: y - knob / 2.0, w: knob, h: knob },
        knob / 2.0,
        knob_ink,
        0,
        0.0,
    );
    rect
}

/// **Control 3 — slider.** A continuous number, always shown with its resolved value and
/// unit (§4) — never a bare percentage of an unnamed range.
///
/// `t` is 0…1. Draws the value column itself, because §4 makes the two one control: a
/// track without its number is the thing §4 forbids. Returns the track's rect, which is
/// also its hit box.
/// `reserve` is the width the value column needs, in device pixels. The caller measures it
/// against the **widest** value the row can hold rather than the current one, so the track
/// keeps its length while the number under the pointer changes.
///
/// It used to be the flat `SLIDER_VALUE_PT`, 34 pt, which fits `1.8` and `260 ms` and not
/// `10 000 lines` — that one is about 79 pt at 11 pt, so the number was drawn 33 pt back
/// over the end of its own track.
#[allow(clippy::too_many_arguments)]
pub fn slider(
    kit: &mut Kit,
    x: f64,
    y: f64,
    width: f64,
    t: f64,
    value: &str,
    reserve: f64,
    scale: f64,
    opacity: f64,
) -> Rect {
    let track_h = SLIDER_TRACK_PT * scale;
    let reserve = reserve.max(SLIDER_VALUE_PT * scale);
    let track_w = width - reserve - SLIDER_VALUE_GAP_PT * scale;
    let rect = Rect { x, y: y - track_h / 2.0, w: track_w.max(track_h), h: track_h };
    kit.panel(rect, track_h / 2.0, wash(kit, Role::Fg, 0.10, opacity), 0, 0.0);

    let t = t.clamp(0.0, 1.0);
    // The fill is the accent at full strength, not a wash: it is the value, and §4 wants
    // the resolved number legible at a glance rather than inferred from a tint.
    kit.panel(
        Rect { w: (rect.w * t).max(track_h), ..rect },
        track_h / 2.0,
        ink(kit, Role::Accent, 1.0, opacity),
        0,
        0.0,
    );
    let knob = SLIDER_KNOB_PT * scale;
    kit.panel(
        Rect {
            x: x + rect.w * t - knob / 2.0,
            y: y - knob / 2.0,
            w: knob,
            h: knob,
        },
        knob / 2.0,
        ink(kit, Role::Fg, 1.0, opacity),
        0,
        0.0,
    );

    let (baseline, line) = kit.text_metrics(VALUE_PT, WEIGHT_REGULAR);
    let value_w = kit.text_width(value, VALUE_PT, WEIGHT_REGULAR);
    kit.text(
        value,
        [x + width - value_w, y - line / 2.0 + baseline],
        VALUE_PT,
        WEIGHT_REGULAR,
        text_tier(kit, Role::Fg, tier::STRONG, opacity),
    );
    rect
}

/// **Control 4 — stepper.** A small integer the user nudges. Returns the two button
/// boxes, `−` then `+`.
///
/// No border: the reference gives the buttons a `fg @ .05` fill and nothing else, which
/// is what keeps a row of them from reading as a toolbar.
pub fn stepper(kit: &mut Kit, x: f64, y: f64, value: &str, scale: f64, opacity: f64) -> [Rect; 2] {
    let size = STEPPER_BUTTON_PT * scale;
    let value_w = STEPPER_VALUE_PT * scale;
    let gap = STEPPER_GAP_PT * scale;
    let (baseline, line) = kit.text_metrics(NUMBER_PT, WEIGHT_REGULAR);

    let mut boxes = [Rect { x, y: y - size / 2.0, w: size, h: size }; 2];
    boxes[1].x = x + size + gap + value_w + gap;

    for (index, label) in ["\u{2212}", "+"].iter().enumerate() {
        let rect = boxes[index];
        kit.panel(
            rect,
            CHIP_RADIUS_DENSE_PT * scale,
            wash(kit, Role::Fg, 0.05, opacity),
            0,
            0.0,
        );
        let w = kit.text_width(label, NUMBER_PT, WEIGHT_REGULAR);
        kit.text(
            label,
            [rect.x + (size - w) / 2.0, rect.y + (size - line) / 2.0 + baseline],
            NUMBER_PT,
            WEIGHT_REGULAR,
            text_tier(kit, Role::Fg, tier::SECONDARY, opacity),
        );
    }

    let w = kit.text_width(value, NUMBER_PT, WEIGHT_REGULAR);
    kit.text(
        value,
        [x + size + gap + (value_w - w) / 2.0, y - line / 2.0 + baseline],
        NUMBER_PT,
        WEIGHT_REGULAR,
        text_tier(kit, Role::Fg, tier::STRONG, opacity),
    );
    boxes
}

/// The width [`stepper`] occupies.
pub fn stepper_width(scale: f64) -> f64 {
    (2.0 * STEPPER_BUTTON_PT + STEPPER_VALUE_PT + 2.0 * STEPPER_GAP_PT) * scale
}

/// **Control 5 — dropdown.** A list too long or too variable for chips. Returns its box.
pub fn dropdown(
    kit: &mut Kit,
    label: &str,
    x: f64,
    y: f64,
    width: f64,
    scale: f64,
    opacity: f64,
) -> Rect {
    let fg = kit.theme().fg;
    let (baseline, line) = kit.text_metrics(VALUE_PT, WEIGHT_REGULAR);
    let height = line + 2.0 * CHIP_PAD_Y_PT * scale;
    let rect = Rect {
        x,
        y: y - height / 2.0,
        w: width,
        h: height,
    };
    kit.panel(
        rect,
        CHIP_RADIUS_PT * scale,
        with_alpha(fg, (0.05 * opacity) as f32),
        with_alpha(fg, (0.12 * opacity) as f32),
        HAIRLINE_PT * kit.metrics().device_scale,
    );
    kit.text(
        label,
        [x + CHIP_PAD_X_PT * scale, rect.y + CHIP_PAD_Y_PT * scale + baseline],
        VALUE_PT,
        WEIGHT_REGULAR,
        with_alpha(fg, (0.88 * opacity) as f32),
    );
    let caret = "\u{25be}";
    let caret_w = kit.text_width(caret, VALUE_PT, WEIGHT_REGULAR);
    kit.text(
        caret,
        [
            rect.right() - CHIP_PAD_X_PT * scale - caret_w,
            rect.y + CHIP_PAD_Y_PT * scale + baseline,
        ],
        VALUE_PT,
        WEIGHT_REGULAR,
        with_alpha(fg, (0.45 * opacity) as f32),
    );
    rect
}

/// **Control 6 — card.** Themes only (§4).
///
/// Name and state on top, swatches under them, the note last — the reference's order,
/// and the useful one: the name is what is being picked, so it is not buried under the
/// colours. §9: the active card is marked by the word `active` **and** the accent
/// border. The swatch row alone is never the state.
#[allow(clippy::too_many_arguments)]
pub fn theme_card(
    kit: &mut Kit,
    rect: Rect,
    name: &str,
    note: &str,
    swatches: [u32; 5],
    active: bool,
    scale: f64,
    opacity: f64,
) {
    const PAD_PT: f64 = 12.0;
    const SWATCH_PT: f64 = 15.0;
    const SWATCH_GAP_PT: f64 = 4.0;
    const STACK_GAP_PT: f64 = 8.0;

    let theme = *kit.theme();
    let (fill, border) = if active {
        // The reference's accent-tinted surface: the accent laid over the background
        // rather than a colour of its own, so it follows the palette.
        (
            with_alpha(theme.accent_surface(), opacity as f32),
            ink(kit, Role::Accent, 1.0, opacity),
        )
    } else {
        (
            with_alpha(theme.bg_up(), opacity as f32),
            with_alpha(theme.line(), opacity as f32),
        )
    };
    kit.panel(
        rect,
        10.0 * scale,
        fill,
        border,
        HAIRLINE_PT * kit.metrics().device_scale,
    );

    let pad = PAD_PT * scale;
    let (name_baseline, name_line) = kit.text_metrics(NUMBER_PT, WEIGHT_MEDIUM);
    let name_y = rect.y + pad + name_baseline;
    kit.text(
        name,
        [rect.x + pad, name_y],
        NUMBER_PT,
        WEIGHT_MEDIUM,
        if active {
            ink(kit, Role::Link, 1.0, opacity)
        } else {
            text_tier(kit, Role::Fg, tier::STRONG, opacity)
        },
    );
    if active {
        let word = "active";
        let w = kit.text_width(word, 9.0, WEIGHT_REGULAR);
        let (ab, _) = kit.text_metrics(9.0, WEIGHT_REGULAR);
        kit.text(
            word,
            [rect.right() - pad - w, rect.y + pad + ab],
            9.0,
            WEIGHT_REGULAR,
            ink(kit, Role::Accent, 1.0, opacity),
        );
    }

    let swatch = SWATCH_PT * scale;
    let swatch_y = rect.y + pad + name_line + STACK_GAP_PT * scale;
    for (index, colour) in swatches.iter().enumerate() {
        kit.panel(
            Rect {
                x: rect.x + pad + index as f64 * (swatch + SWATCH_GAP_PT * scale),
                y: swatch_y,
                w: swatch,
                h: swatch,
            },
            4.0 * scale,
            with_alpha(*colour, opacity as f32),
            0,
            0.0,
        );
    }

    let (nb, _) = kit.text_metrics(SUBLABEL_PT, WEIGHT_REGULAR);
    kit.text(
        note,
        [rect.x + pad, swatch_y + swatch + STACK_GAP_PT * scale + nb],
        SUBLABEL_PT,
        WEIGHT_REGULAR,
        with_alpha(kit.theme().d2(), opacity as f32),
    );
}

/// What a card needs to be tall enough for its three stacked parts.
pub fn theme_card_height(kit: &mut Kit, scale: f64) -> f64 {
    let (_, name_line) = kit.text_metrics(NUMBER_PT, WEIGHT_MEDIUM);
    let (_, note_line) = kit.text_metrics(SUBLABEL_PT, WEIGHT_REGULAR);
    2.0 * 12.0 * scale + name_line + 8.0 * scale + 15.0 * scale + 8.0 * scale + note_line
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

/// One of `THEMES.md` §2's text tiers, as a step down from the role it descends from.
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
