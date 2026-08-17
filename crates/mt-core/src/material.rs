//! The window substrate (`MATERIALS.md`).
//!
//! A material is the surface the window is made of: the procedural substrate drawn
//! under everything else, in place of a flat background fill.
//!
//! `MATERIALS.md` treats materials and palettes as two orthogonal axes. **This build
//! ships them as one.** Each of the four materials is part of a palette — see
//! [`Theme::material`](crate::Theme::material) — so the user picks a surface the same
//! way they pick colours, from the same card grid, and the other fourteen palettes
//! render exactly as they did before any of this existed.
//!
//! What §0's invariant still buys, and what this module must not break: choosing a
//! material palette changes background pixels and §4's four chrome rows. Glyph geometry,
//! cell metrics, the type ladder and every motion spec are untouched by it.
//!
//! This module owns the numbers; `mt-gpu`'s shader owns the pixels.

use crate::theme::{oklab, srgb_to_linear};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Material {
    AnodisedObsidian = 0,
    DarkCeramic = 1,
    CarbonSurface = 2,
    SmokedGlass = 3,
}

/// §8 is the default and the one every screenshot ships with.
pub const DEFAULT: Material = Material::AnodisedObsidian;

impl Material {
    /// Card order: the default first, then the other three in the reference file's own
    /// order.
    pub const ALL: [Self; 4] = [
        Self::AnodisedObsidian,
        Self::DarkCeramic,
        Self::CarbonSurface,
        Self::SmokedGlass,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::AnodisedObsidian => "anodised-obsidian",
            Self::DarkCeramic => "dark-ceramic",
            Self::CarbonSurface => "carbon-surface",
            Self::SmokedGlass => "smoked-glass",
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AnodisedObsidian => "Anodised Obsidian",
            Self::DarkCeramic => "Dark Ceramic",
            Self::CarbonSurface => "Carbon Surface",
            Self::SmokedGlass => "Smoked Glass",
        }
    }

    /// The material's own descriptor, from its section epigraph.
    #[must_use]
    pub const fn note(self) -> &'static str {
        match self {
            Self::AnodisedObsidian => "pulp \u{b7} anodised brush \u{b7} oled depth",
            Self::DarkCeramic => "ceramic \u{b7} luxury \u{b7} sintered",
            Self::CarbonSurface => "carbon \u{b7} engineering \u{b7} industrial",
            Self::SmokedGlass => "glass \u{b7} reflection \u{b7} layered",
        }
    }

    #[must_use]
    pub fn by_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }

    /// The three stops of the base radial, as authored for the Metalterm palette
    /// (§5.1, §6.1, §7.1, §8.1).
    #[must_use]
    pub const fn base_stops(self) -> [u32; 3] {
        match self {
            Self::AnodisedObsidian => [0x1413_17ff, 0x0d0c_0fff, 0x0707_09ff],
            Self::DarkCeramic => [0x1617_20ff, 0x1011_16ff, 0x0b0b_0eff],
            Self::CarbonSurface => [0x1516_1bff, 0x0f10_14ff, 0x0a0a_0dff],
            Self::SmokedGlass => [0x1214_1aff, 0x0d0f_13ff, 0x0809_0cff],
        }
    }

    /// Base radial geometry — `[cx, cy, rx, ry, mid_stop]`, as fractions of the window.
    #[must_use]
    pub const fn base_geometry(self) -> [f32; 5] {
        match self {
            Self::AnodisedObsidian => [0.46, -0.16, 1.36, 1.18, 0.46],
            Self::DarkCeramic => [0.30, -0.08, 1.40, 1.20, 0.46],
            Self::CarbonSurface => [0.62, -0.12, 1.28, 1.16, 0.46],
            Self::SmokedGlass => [0.56, -0.14, 1.34, 1.20, 0.48],
        }
    }

    /// `[cx, cy, rx, ry, inner_stop, amount]` for the corner occlusion (§5–§8, slot 8).
    #[must_use]
    pub const fn ao(self) -> [f32; 6] {
        match self {
            Self::AnodisedObsidian => [0.46, 0.44, 1.20, 1.00, 0.46, 0.60],
            Self::DarkCeramic => [0.40, 0.44, 1.20, 1.00, 0.48, 0.50],
            Self::CarbonSurface => [0.52, 0.46, 1.20, 1.00, 0.46, 0.56],
            Self::SmokedGlass => [0.56, 0.46, 1.26, 1.06, 0.46, 0.50],
        }
    }
}

/// Chroma in oklab. Public because `mt-gpu` needs it for §9's high-chroma glow clamp,
/// and two implementations of "how colourful is this accent" would be two answers.
#[must_use]
pub fn chroma_of(rgba: u32) -> f64 {
    let lab = oklab(rgba);
    lab[1].hypot(lab[2])
}

/// **CIE L\***, which is what the Resolved tables' ΔL\* numbers are in.
///
/// Deliberately not `oklab(rgba)[0]`: oklab's L is a different lightness on a different
/// scale, and measuring one against a target stated in the other produces a plausible
/// table of wrong numbers.
#[must_use]
pub fn lstar_of(rgba: u32) -> f64 {
    let lin = |shift: u32| srgb_to_linear(f64::from((rgba >> shift) & 0xff) / 255.0);
    let y = 0.212_639 * lin(24) + 0.715_169 * lin(16) + 0.072_192 * lin(8);
    if y > 216.0 / 24389.0 {
        116.0 * y.cbrt() - 16.0
    } else {
        y * 24389.0 / 27.0
    }
}

/// §9's cross-palette transplant is deliberately **not** implemented.
///
/// §9 treats materials and palettes as orthogonal — 4 × 14, all legal — and gives an
/// oklch formula for retargeting a material's base stops onto another theme's
/// background. This build does not need it: the four materials ship *as* four palettes,
/// each authored on its own body ([`Material::base_stops`]'s middle stop is that
/// palette's `bg`), and the other fourteen palettes carry no material at all. There is
/// no combination left for the transplant to serve.
///
/// If the two axes are ever split apart again, the formula is §9 and the thing to know
/// before implementing it is that its pseudo-code contradicts its prose: assigning
/// `h = h(theme.bg)` to every stop erases exactly the blue-shifted-versus-warm
/// distinction the surrounding sentence says the transplant preserves. Rotate the hue by
/// the delta instead of replacing it.
const _SECTION_9_NOT_IMPLEMENTED: () = ();

/// A card-sized preview of a material, RGBA8, row-major, `w * h * 4` bytes.
///
/// `MATERIALS.md` §0 asks the settings swatch to be "the same shader… not a screenshot".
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

            let tb = (((p[0] - f64::from(geometry[0]) * sw) / (f64::from(geometry[2]) * sw))
                .powi(2)
                + ((p[1] - f64::from(geometry[1]) * sh) / (f64::from(geometry[3]) * sh)).powi(2))
            .sqrt()
            .clamp(0.0, 1.0);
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
                    c = over(c, [0.89, 0.85, 0.79], 0.028 * (1.0 - (t2 / 0.26).clamp(0.0, 1.0)));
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
                    c = over(c, [0.886, 0.847, 0.788], 0.030 * (1.0 - (t2 / 0.26).clamp(0.0, 1.0)));
                    // The glass edge catching light, top and bottom.
                    if p[1] < 1.0 {
                        c = over(c, white(1.0), 0.07);
                    }
                    if p[1] > sh - 1.0 {
                        c = over(c, white(1.0), 0.03);
                    }
                }
            }

            let ta = (((p[0] - f64::from(ao[0]) * sw) / (f64::from(ao[2]) * sw)).powi(2)
                + ((p[1] - f64::from(ao[1]) * sh) / (f64::from(ao[3]) * sh)).powi(2))
            .sqrt();
            let occlusion = 1.0
                - f64::from(ao[5])
                    * ((ta - f64::from(ao[4])) / (1.0 - f64::from(ao[4]))).clamp(0.0, 1.0);

            let i = (y * w + x) * 4;
            for channel in 0..3 {
                out[i + channel] = ((c[channel] * occlusion).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            out[i + 3] = 255;
        }
    }
}

/// Unpacked gamma-space triples, for the shader's uniform block and the card preview.
#[must_use]
pub fn stops_f32(stops: [u32; 3]) -> [[f32; 4]; 3] {
    let mut out = [[0.0f32; 4]; 3];
    for (slot, packed) in stops.iter().enumerate() {
        out[slot] = [
            ((packed >> 24) & 0xff) as f32 / 255.0,
            ((packed >> 16) & 0xff) as f32 / 255.0,
            ((packed >> 8) & 0xff) as f32 / 255.0,
            1.0,
        ];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The preview fills every pixel and stays inside the material's own range: dark,
    /// opaque, and never black — a card that came out flat black would read as a bug in
    /// the app rather than as a surface.
    #[test]
    fn every_material_previews_as_a_dark_opaque_surface() {
        let (w, h) = (160usize, 100usize);
        let mut buf = vec![0u8; w * h * 4];
        for m in Material::ALL {
            buf.fill(0);
            preview(m, 0xffb4_6eff, w, h, &mut buf);
            assert!(buf.chunks_exact(4).all(|p| p[3] == 255), "{m:?} left holes");
            let mean: f64 = buf.chunks_exact(4).map(|p| f64::from(p[1])).sum::<f64>()
                / (w * h) as f64;
            assert!(
                (4.0..40.0).contains(&mean),
                "{m:?} previews at a mean green of {mean:.1}"
            );
            // The lighting has to be visible as a gradient, not a flat fill.
            let min = buf.chunks_exact(4).map(|p| p[1]).min().unwrap();
            let max = buf.chunks_exact(4).map(|p| p[1]).max().unwrap();
            assert!(
                max - min >= 6,
                "{m:?} previews flat: green spans {min}..{max}"
            );
        }
    }

    /// The four are distinguishable from each other at card size. If they were not, the
    /// grid would be four cards with the same name in different words.
    #[test]
    fn the_four_previews_do_not_look_alike() {
        let (w, h) = (160usize, 100usize);
        let shots: Vec<Vec<u8>> = Material::ALL
            .iter()
            .map(|m| {
                let mut buf = vec![0u8; w * h * 4];
                preview(*m, 0xffb4_6eff, w, h, &mut buf);
                buf
            })
            .collect();
        for a in 0..shots.len() {
            for b in a + 1..shots.len() {
                let diff: u32 = shots[a]
                    .iter()
                    .zip(shots[b].iter())
                    .map(|(x, y)| u32::from(x.abs_diff(*y)))
                    .sum();
                let per_pixel = f64::from(diff) / (w * h) as f64;
                assert!(
                    per_pixel > 1.0,
                    "{:?} and {:?} differ by {per_pixel:.2}/pixel",
                    Material::ALL[a],
                    Material::ALL[b]
                );
            }
        }
    }

    /// `MATERIALS.md`'s table, and the default it names.
    #[test]
    fn the_four_materials_are_the_four_approved_ones() {
        let keys: Vec<&str> = Material::ALL.iter().map(|m| m.key()).collect();
        assert_eq!(
            keys,
            vec![
                "anodised-obsidian",
                "dark-ceramic",
                "carbon-surface",
                "smoked-glass"
            ]
        );
        assert_eq!(DEFAULT, Material::AnodisedObsidian);
    }

    #[test]
    fn every_key_round_trips() {
        for m in Material::ALL {
            assert_eq!(Material::by_key(m.key()), Some(m));
        }
        assert_eq!(Material::by_key("carbon-fibre"), None);
    }

    /// A material's base ladder runs light to dark. A stop order that inverted would
    /// turn the corner falloff inside out and light the window from its edges.
    #[test]
    fn every_base_ladder_runs_light_to_dark() {
        for m in Material::ALL {
            let l: Vec<f64> = m.base_stops().iter().map(|s| lstar_of(*s)).collect();
            assert!(
                l[0] > l[1] && l[1] > l[2],
                "{m:?}'s ladder is {l:?}, which is not monotonic"
            );
        }
    }

    /// CIE L\* and oklab L are different scales, and this module must not confuse them.
    #[test]
    fn lstar_is_cie_not_oklab() {
        // Mid grey #808080 is L* ≈ 53.6 in CIE, ≈ 0.60 in oklab.
        let l = lstar_of(0x8080_80ff);
        assert!((l - 53.6).abs() < 0.5, "L* of mid grey came out {l}");
        assert!(lstar_of(0x0000_00ff) < 0.001);
        assert!((lstar_of(0xffff_ffff) - 100.0).abs() < 0.001);
    }
}
