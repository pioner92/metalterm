//! The settings card previews.
//!
//! Split out of `material.rs` under this repository's file-size rule: with all twenty-one
//! materials the parent crossed the 900-line warn, and this is the seam — every line here
//! is one material's card and none of it is read by the window. The tables it evaluates
//! stay next door, so there is still exactly one place each number is written down.

use super::{Base, Material};

/// A card-sized preview of a material, RGBA8, row-major, `w * h * 4` bytes.
///
/// The design asks the settings swatch to be "the same shader… not a screenshot".
/// This is the same *numbers* — one source of truth for the base radial, the lighting
/// sheets, the signature glow and the corner occlusion — evaluated on the CPU instead of
/// through a second `CAMetalLayer` per card inside a scrolling document. Four extra
/// drawables in an `NSScrollView` would be four more surfaces the window server
/// composites, for a 160-point preview.
///
/// What it leaves out, and why that is honest at this size: slots 2–5, the noise. The
/// tiles live in `mt-gpu` (they are baked into that binary), and §12's own acceptance
/// criterion is that no layer exceeds 2 % luminance over the base within a text row — on
/// a card a few points tall that is well under one step of 8-bit. What a card has to
/// show truthfully is the body colour, the studio lighting and the corner falloff, and
/// those are all here.
pub fn preview(material: Material, accent: u32, w: usize, h: usize, out: &mut [u8]) {
    let stops = material.base_stops();
    let unpack = |c: u32| {
        [
            f64::from((c >> 24) & 0xff) / 255.0,
            f64::from((c >> 16) & 0xff) / 255.0,
            f64::from((c >> 8) & 0xff) / 255.0,
        ]
    };
    let (c0, c1, c2) = (unpack(stops[0]), unpack(stops[1]), unpack(stops[2]));
    let geometry = material.base_geometry();
    let ao = material.ao();
    let ao_tint = material.ao_tint().map(unpack);
    let accent = unpack(accent);
    let (sw, sh) = (w as f64, h as f64);

    // The same gradient geometry as §2.2, in the card's own box.
    let grad_t = |p: [f64; 2], degrees: f64| {
        let th = degrees.to_radians();
        let d = [th.sin(), -th.cos()];
        let len = (sw * th.sin()).abs() + (sh * th.cos()).abs();
        0.5 + ((p[0] - 0.5 * sw) * d[0] + (p[1] - 0.5 * sh) * d[1]) / len.max(1e-4)
    };
    let over = |c: [f64; 3], s: [f64; 3], a: f64| {
        let a = a.clamp(0.0, 1.0);
        [
            c[0] + (s[0] - c[0]) * a,
            c[1] + (s[1] - c[1]) * a,
            c[2] + (s[2] - c[2]) * a,
        ]
    };
    let white = |v: f64| [v, v, v];

    for y in 0..h {
        for x in 0..w {
            let p = [x as f64 + 0.5, y as f64 + 0.5];

            let tb = match material.base_kind() {
                Base::Radial => {
                    (((p[0] - f64::from(geometry[0]) * sw) / (f64::from(geometry[2]) * sw)).powi(2)
                        + ((p[1] - f64::from(geometry[1]) * sh) / (f64::from(geometry[3]) * sh))
                            .powi(2))
                    .sqrt()
                    .clamp(0.0, 1.0)
                }
                Base::Linear => grad_t(p, f64::from(geometry[0])).clamp(0.0, 1.0),
            };
            let mid = f64::from(geometry[4]);
            let mut c = if tb < mid {
                let t = tb / mid;
                [
                    c0[0] + (c1[0] - c0[0]) * t,
                    c0[1] + (c1[1] - c0[1]) * t,
                    c0[2] + (c1[2] - c0[2]) * t,
                ]
            } else {
                let t = (tb - mid) / (1.0 - mid);
                [
                    c1[0] + (c2[0] - c1[0]) * t,
                    c1[1] + (c2[1] - c1[1]) * t,
                    c1[2] + (c2[2] - c1[2]) * t,
                ]
            };

            match material {
                Material::AnodisedObsidian => {
                    let t = grad_t(p, 118.0);
                    c = over(c, white(0.94), 0.032 * (1.0 - (t / 0.40).clamp(0.0, 1.0)));
                    // The signature: warm ambient at the prompt corner, 14 % / 96 %.
                    let g = [0.14 * sw, 0.96 * sh];
                    let tg = (((p[0] - g[0]) / (0.58 * sw)).powi(2)
                        + ((p[1] - g[1]) / (0.42 * sh)).powi(2))
                    .sqrt();
                    let ga = if tg <= 0.46 {
                        0.055 + (0.012 - 0.055) * (tg / 0.46)
                    } else if tg <= 0.74 {
                        0.012 * (1.0 - (tg - 0.46) / 0.28)
                    } else {
                        0.0
                    };
                    c = over(c, accent, ga);
                }
                Material::DarkCeramic => {
                    // The 112° softbox, and the warm bounce off the bottom edge.
                    let t = grad_t(p, 112.0);
                    let a = if t <= 0.06 {
                        0.0
                    } else if t <= 0.26 {
                        0.05 * (t - 0.06) / 0.20
                    } else if t <= 0.44 {
                        0.05 + (0.012 - 0.05) * (t - 0.26) / 0.18
                    } else if t <= 0.62 {
                        0.012 * (1.0 - (t - 0.44) / 0.18)
                    } else {
                        0.0
                    };
                    c = over(c, [0.93, 0.95, 1.0], a);
                    let t2 = 1.0 - p[1] / sh;
                    c = over(
                        c,
                        [0.89, 0.85, 0.79],
                        0.028 * (1.0 - (t2 / 0.26).clamp(0.0, 1.0)),
                    );
                }
                Material::CarbonSurface => {
                    // Two 122° sheets, with the empty band held open between them.
                    let t = grad_t(p, 122.0);
                    let a = 0.030 * (1.0 - (t / 0.34).clamp(0.0, 1.0))
                        + 0.016 * ((t - 0.70) / 0.30).clamp(0.0, 1.0);
                    c = over(c, [0.886, 0.925, 1.0], a);
                }
                Material::SmokedGlass => {
                    let t1 = grad_t(p, 128.0);
                    let a = if t1 <= 0.22 {
                        0.055 + (0.012 - 0.055) * (t1 / 0.22)
                    } else if t1 <= 0.40 {
                        0.012 * (1.0 - (t1 - 0.22) / 0.18)
                    } else {
                        0.0
                    };
                    c = over(c, [0.808, 0.878, 1.0], a);
                    let t2 = grad_t(p, 300.0);
                    c = over(
                        c,
                        [0.886, 0.847, 0.788],
                        0.030 * (1.0 - (t2 / 0.26).clamp(0.0, 1.0)),
                    );
                    // The glass edge catching light, top and bottom.
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.07);
                    }
                    if p[1] > sh - 1.0 {
                        c = over(c, white(1.0), 0.03);
                    }
                }
                // ---- `MATERIALS_ARCHIVE.md`'s six ------------------------------------
                //
                // Same three things every card shows — body, studio lighting, corner
                // falloff — and the same omission as the four above: slots 2–5, the
                // noise, live in `mt-gpu`.
                Material::ObsidianPaper => {
                    // §2.1's one sheet, and slot 7 is empty on purpose: "there is no
                    // signature layer, and adding one is how this material stops being
                    // paper." It must die by 44 % of the width or it becomes a sweep.
                    let t = grad_t(p, 158.0);
                    c = over(
                        c,
                        [1.0, 242.0 / 255.0, 222.0 / 255.0],
                        0.038 * (1.0 - (t / 0.44).clamp(0.0, 1.0)),
                    );
                }
                Material::SoftOled => {
                    // §3.1: a flat `#050507` and one ambient dome. Everything the card
                    // has to show is the dome, because the base is a constant.
                    let td = (((p[0] - 0.50 * sw) / (1.50 * sw)).powi(2)
                        + ((p[1] + 0.22 * sh) / (0.88 * sh)).powi(2))
                    .sqrt();
                    let a = if td <= 0.42 {
                        0.075 + (0.022 - 0.075) * (td / 0.42)
                    } else if td <= 0.72 {
                        0.022 * (1.0 - (td - 0.42) / 0.30)
                    } else {
                        0.0
                    };
                    let hue = if td <= 0.42 {
                        [196.0 / 255.0, 210.0 / 255.0, 236.0 / 255.0]
                    } else {
                        [150.0 / 255.0, 166.0 / 255.0, 196.0 / 255.0]
                    };
                    c = over(c, hue, a);
                    // §3.1's slot 7 — 1.5 pt of edge light on the top border, "the
                    // entire signature". One row at card scale.
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.05);
                    }
                }
                Material::VolcanicStone => {
                    // The grazing 104° sheet — §4.2's "only material in the reference lit
                    // from the side". The specks are slot 7 and live in the shader.
                    let t = grad_t(p, 104.0);
                    c = over(
                        c,
                        [232.0 / 255.0, 236.0 / 255.0, 248.0 / 255.0],
                        0.026 * (1.0 - (t / 0.52).clamp(0.0, 1.0)),
                    );
                }
                Material::GraphiteFabric => {
                    // One diffuse dome, no direction at all (§5.2). The weave is 3 pt and
                    // could not survive a 160 × 100 card even if the card drew it.
                    let td = (((p[0] - 0.50 * sw) / (0.90 * sw)).powi(2)
                        + ((p[1] - 0.08 * sh) / (0.70 * sh)).powi(2))
                    .sqrt();
                    c = over(
                        c,
                        [238.0 / 255.0, 238.0 / 255.0, 248.0 / 255.0],
                        0.030 * (1.0 - (td / 0.68).clamp(0.0, 1.0)),
                    );
                }
                Material::LiquidGraphite => {
                    // Two 96° sheens, cool head and warm tail — §6.2's "highlight metal
                    // gives when it has direction". The six-stop one first.
                    let t = grad_t(p, 96.0);
                    let a = if t <= 0.22 {
                        0.012 + (0.004 - 0.012) * (t / 0.22)
                    } else if t <= 0.40 {
                        0.004 * (1.0 - (t - 0.22) / 0.18)
                    } else if t <= 0.62 {
                        0.009 * ((t - 0.40) / 0.22)
                    } else if t <= 0.84 {
                        0.009 + (0.002 - 0.009) * (t - 0.62) / 0.22
                    } else {
                        0.002 + (0.011 - 0.002) * (t - 0.84) / 0.16
                    };
                    c = over(c, white(1.0), a);
                    c = over(
                        c,
                        [232.0 / 255.0, 238.0 / 255.0, 1.0],
                        0.038 * (1.0 - (t / 0.30).clamp(0.0, 1.0)),
                    );
                    c = over(
                        c,
                        [226.0 / 255.0, 216.0 / 255.0, 201.0 / 255.0],
                        0.022 * ((t - 0.66) / 0.34).clamp(0.0, 1.0),
                    );
                }
                Material::SoftTouchPolymer => {
                    // The desk bounce, from below and warm. §7.1's base is already
                    // lightest at the bottom; this sits under it.
                    let tb = (((p[0] - 0.34 * sw) / (1.20 * sw)).powi(2)
                        + ((p[1] - 1.00 * sh) / (0.80 * sh)).powi(2))
                    .sqrt();
                    c = over(
                        c,
                        [1.0, 226.0 / 255.0, 190.0 / 255.0],
                        0.045 * (1.0 - (tb / 0.62).clamp(0.0, 1.0)),
                    );
                }
                // ---- `MATERIALS_SHELVED.md`'s six, and §14's one ---------------------
                Material::MeteoriteSteel => {
                    // The 57° polish. §2.1: it must cross both band systems off-square —
                    // at 34° or −27° exactly the material collapses into a weave.
                    let t = grad_t(p, 57.0);
                    let a = if t <= 0.04 {
                        0.0
                    } else if t <= 0.24 {
                        0.05 * (t - 0.04) / 0.20
                    } else if t <= 0.38 {
                        0.05 + (0.008 - 0.05) * (t - 0.24) / 0.14
                    } else if t <= 0.58 {
                        0.008 * (1.0 - (t - 0.38) / 0.20)
                    } else {
                        0.0
                    };
                    c = over(c, [214.0 / 255.0, 228.0 / 255.0, 1.0], a);
                    let t2 = grad_t(p, 237.0);
                    c = over(
                        c,
                        [1.0, 214.0 / 255.0, 180.0 / 255.0],
                        0.02 * (1.0 - (t2 / 0.26).clamp(0.0, 1.0)),
                    );
                }
                // Same omission as above: slots 2–5, the noise, live in `mt-gpu`. It
                // costs 12 and 15 more than it costs the others, because on those two
                // the *identity* is a dust field; what a card can honestly show of them
                // is the body and the light, and a card is not where a 1 pt flake would
                // survive resampling anyway.
                Material::ForgedCarbon => {
                    // The wet gloss, dead at 26 % — §14.1's second load-bearing number.
                    let t = grad_t(p, 163.0);
                    let a = if t <= 0.11 {
                        0.075 + (0.014 - 0.075) * (t / 0.11)
                    } else if t <= 0.26 {
                        0.014 * (1.0 - (t - 0.11) / 0.15)
                    } else {
                        0.0
                    };
                    c = over(c, [236.0 / 255.0, 242.0 / 255.0, 1.0], a);
                    // The hotspot: the only sharp highlight in the whole set.
                    let ts = (((p[0] - 0.68 * sw) / (0.54 * sw)).powi(2)
                        + ((p[1] + 0.06 * sh) / (0.24 * sh)).powi(2))
                    .sqrt();
                    c = over(
                        c,
                        [244.0 / 255.0, 248.0 / 255.0, 1.0],
                        0.05 * (1.0 - (ts / 0.68).clamp(0.0, 1.0)),
                    );
                    let tc = grad_t(p, 300.0);
                    c = over(
                        c,
                        [210.0 / 255.0, 224.0 / 255.0, 1.0],
                        0.018 * (1.0 - (tc / 0.20).clamp(0.0, 1.0)),
                    );
                    // The clearcoat, at the same halved alpha and 106 pt reach the
                    // shader uses; scaled to the card so the ratio survives.
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.11);
                    }
                    let t = ((sh - p[1]) / (0.137 * sh).max(1.0)).clamp(0.0, 1.0);
                    c = over(c, [0.0, 0.0, 0.0], 0.41 * (1.0 - t));
                }
                Material::UrushiNightfall => {
                    let t = grad_t(p, 128.0);
                    let a = if t <= 0.18 {
                        0.05 + (0.01 - 0.05) * (t / 0.18)
                    } else if t <= 0.40 {
                        0.01 * (1.0 - (t - 0.18) / 0.22)
                    } else {
                        0.0
                    };
                    c = over(c, [1.0, 240.0 / 255.0, 225.0 / 255.0], a);
                    let t2 = grad_t(p, 310.0);
                    c = over(
                        c,
                        [1.0, 226.0 / 255.0, 190.0 / 255.0],
                        0.022 * (1.0 - (t2 / 0.22).clamp(0.0, 1.0)),
                    );
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.10);
                    }
                    let t = ((sh - p[1]) / (0.149 * sh).max(1.0)).clamp(0.0, 1.0);
                    c = over(c, [0.0, 0.0, 0.0], 0.425 * (1.0 - t));
                }
                Material::CharredOak => {
                    // 2.6 %, the weakest lighting in the set, and the ember under it.
                    let t = grad_t(p, 152.0);
                    c = over(
                        c,
                        [1.0, 240.0 / 255.0, 222.0 / 255.0],
                        0.026 * (1.0 - (t / 0.42).clamp(0.0, 1.0)),
                    );
                    let te = (((p[0] - 0.50 * sw) / (1.10 * sw)).powi(2)
                        + ((p[1] - 1.12 * sh) / (0.60 * sh)).powi(2))
                    .sqrt();
                    c = over(
                        c,
                        [1.0, 150.0 / 255.0, 80.0 / 255.0],
                        0.035 * (1.0 - (te / 0.64).clamp(0.0, 1.0)),
                    );
                }
                Material::DeepField => {
                    // The one card with no lighting term at all: §6.1's slot 6 is empty,
                    // and the nebula is emissive. Its numbers are not scaled by the
                    // sheen slider in the shader either (§6.5), which is why the card
                    // and the window agree on it without a channel between them.
                    let tn = (((p[0] - 0.70 * sw) / (1.20 * sw)).powi(2)
                        + ((p[1] + 0.12 * sh) / (0.74 * sh)).powi(2))
                    .sqrt();
                    let a = if tn <= 0.40 {
                        0.085 + (0.024 - 0.085) * (tn / 0.40)
                    } else if tn <= 0.68 {
                        0.024 * (1.0 - (tn - 0.40) / 0.28)
                    } else {
                        0.0
                    };
                    let neb = [126.0 / 255.0, 146.0 / 255.0, 206.0 / 255.0];
                    let far = [96.0 / 255.0, 112.0 / 255.0, 168.0 / 255.0];
                    let k = (tn / 0.40).clamp(0.0, 1.0);
                    let hue = [
                        neb[0] + (far[0] - neb[0]) * k,
                        neb[1] + (far[1] - neb[1]) * k,
                        neb[2] + (far[2] - neb[2]) * k,
                    ];
                    c = over(c, hue, a);
                }
                Material::NocturneVelvet => {
                    // §5.1's three inverted radials: two grazing edges and a bottom
                    // bloom. The base is already lit from below and the AO centre pushed
                    // high; this is the rest of the inversion.
                    let radial = |cx: f64, cy: f64, rx: f64, ry: f64| {
                        (((p[0] - cx * sw) / (rx * sw)).powi(2)
                            + ((p[1] - cy * sh) / (ry * sh)).powi(2))
                        .sqrt()
                    };
                    let graze = [226.0 / 255.0, 220.0 / 255.0, 1.0];
                    let tl = radial(-0.06, 0.50, 0.46, 1.20);
                    c = over(c, graze, 0.038 * (1.0 - (tl / 0.70).clamp(0.0, 1.0)));
                    let tr = radial(1.06, 0.50, 0.46, 1.20);
                    c = over(c, graze, 0.030 * (1.0 - (tr / 0.70).clamp(0.0, 1.0)));
                    let tb = radial(0.50, 1.10, 0.96, 0.62);
                    c = over(
                        c,
                        [224.0 / 255.0, 212.0 / 255.0, 1.0],
                        0.042 * (1.0 - (tb / 0.66).clamp(0.0, 1.0)),
                    );
                }
                Material::SlateVellum => {
                    // The slate's 140° sheet, then the vellum laid flat over it. No
                    // plate: the reference was redrawn as one flat surface whose depth is
                    // the difference between two grain scales, and the card shows the two
                    // bodies and the sheen's edge because that is all a card can show.
                    let t = grad_t(p, 140.0);
                    c = over(
                        c,
                        [232.0 / 255.0, 238.0 / 255.0, 1.0],
                        0.026 * (1.0 - (t / 0.42).clamp(0.0, 1.0)),
                    );
                    let tv = grad_t(p, 168.0);
                    let a = if tv <= 0.46 {
                        0.042 + (0.012 - 0.042) * (tv / 0.46)
                    } else {
                        0.012 + (0.005 - 0.012) * (tv - 0.46) / 0.54
                    };
                    c = over(c, white(1.0), a);
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.10);
                    }
                    let tf = ((sh - p[1]) / (0.132 * sh).max(1.0)).clamp(0.0, 1.0);
                    c = over(c, [0.0, 0.0, 0.0], 0.40 * (1.0 - tf));
                }
                // ---- the light four (`MATERIALS_LIGHT.md` §6) ------------------------
                //
                // Same three things a dark card shows — body, lighting, falloff — with
                // §1's inversions applied: the sheets are narrow and strong instead of
                // wide and faint, and the depth cue is a coat edge rather than a defocus.
                Material::BoneChina => {
                    // One 158° window reflection, 72 % at the corner and dead by 48 %.
                    let t = grad_t(p, 158.0);
                    let a = if t <= 0.26 {
                        0.72 + (0.14 - 0.72) * (t / 0.26)
                    } else if t <= 0.48 {
                        0.14 * (1.0 - (t - 0.26) / 0.22)
                    } else {
                        0.0
                    };
                    c = over(c, white(1.0), a);
                    // §1's fourth inversion: with no deeper black to fall into, coat
                    // thickness is the only z-cue left. A lit top edge, and an inner
                    // bottom shadow in the glaze's own warm hue.
                    //
                    // **Half of §6.1's `.20`, and 7.25 % of the height rather than a
                    // third of it.** The CSS is `inset 0 -34px 44px -34px`, and both
                    // numbers come out of taking the blur seriously: a 44 pt blur puts
                    // roughly half the nominal alpha at the border it is convolved
                    // across, and 34 pt of offset plus half the blur is a 56 pt reach —
                    // 7.25 % of the 772 pt window the reference is drawn at. Read
                    // literally as a linear ramp at full alpha it is a 262 pt band that
                    // takes `d` to 2.87 : 1 over the status bar, which is darker than any
                    // of the other twenty materials puts its own ink.
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.90);
                    }
                    let t = ((sh - p[1]) / (0.0725 * sh).max(1.0)).clamp(0.0, 1.0);
                    c = over(
                        c,
                        [120.0 / 255.0, 100.0 / 255.0, 78.0 / 255.0],
                        0.10 * (1.0 - t),
                    );
                }
                Material::ColdPressed => {
                    // One 150° sheet at 50 %, dead by 40 %. No depth layer at all: §6.2
                    // says this material is one plane, and that is the whole of it.
                    let t = grad_t(p, 150.0);
                    c = over(c, white(1.0), 0.50 * (1.0 - (t / 0.40).clamp(0.0, 1.0)));
                }
                Material::SunlitAlabaster => {
                    // Subsurface glow at 16 % / 4 %, warm, with no specular anywhere.
                    let tg = (((p[0] - 0.16 * sw) / (0.74 * sw)).powi(2)
                        + ((p[1] - 0.04 * sh) / (0.62 * sh)).powi(2))
                    .sqrt();
                    let a = if tg <= 0.44 {
                        0.55 + (0.16 - 0.55) * (tg / 0.44)
                    } else if tg <= 0.68 {
                        0.16 * (1.0 - (tg - 0.44) / 0.24)
                    } else {
                        0.0
                    };
                    // Two stops, warm and warmer — the glow is a light *inside* the
                    // stone, so it carries the body's hue rather than white's.
                    let glow = if tg <= 0.44 {
                        [1.0, 222.0 / 255.0, 160.0 / 255.0]
                    } else {
                        [1.0, 230.0 / 255.0, 180.0 / 255.0]
                    };
                    c = over(c, glow, a);
                }
                Material::BrushedAluminium => {
                    // Two sweeps, 96° in and 276° out: real metal returns light twice,
                    // and one sweep reads as a gradient rather than as a surface.
                    let t = grad_t(p, 96.0);
                    let a = if t <= 0.04 {
                        0.80
                    } else if t <= 0.26 {
                        0.80 + (0.10 - 0.80) * (t - 0.04) / 0.22
                    } else if t <= 0.48 {
                        0.10 * (1.0 - (t - 0.26) / 0.22)
                    } else if t <= 0.64 {
                        0.0
                    } else {
                        // Clamped at the last stop, as the shader's `rampStops5` holds
                        // `a4` past `t = 0.96`. Left to keep climbing it reaches 0.47 in
                        // the corner and the card is brighter there than the window.
                        0.42 * ((t - 0.64) / 0.32).min(1.0)
                    };
                    c = over(c, white(1.0), a);
                    // A panel, not a stack: one lit edge and one dark one, both 1 pt.
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.95);
                    }
                    if p[1] > sh - 1.0 {
                        c = over(c, [74.0 / 255.0, 86.0 / 255.0, 100.0 / 255.0], 0.12);
                    }
                }
            }

            let ta = (((p[0] - f64::from(ao[0]) * sw) / (f64::from(ao[2]) * sw)).powi(2)
                + ((p[1] - f64::from(ao[1]) * sh) / (f64::from(ao[3]) * sh)).powi(2))
            .sqrt();
            let ramp = ((ta - f64::from(ao[4])) / (1.0 - f64::from(ao[4]))).clamp(0.0, 1.0);
            let c = match ao_tint {
                // Light: mix toward the material's own hue. See `Material::ao_tint`.
                Some(tint) => over(c, tint, f64::from(ao[5]) * ramp),
                // Dark: scale down. On a near-black body this and the mix agree.
                None => {
                    let occlusion = 1.0 - f64::from(ao[5]) * ramp;
                    [c[0] * occlusion, c[1] * occlusion, c[2] * occlusion]
                }
            };

            let i = (y * w + x) * 4;
            for channel in 0..3 {
                out[i + channel] = (c[channel].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            out[i + 3] = 255;
        }
    }
}
