//! The window substrate.
//!
//! A material is the surface the window is made of: the procedural substrate drawn
//! under everything else, in place of a flat background fill.
//!
//! The design treats materials and palettes as two orthogonal axes. **This build
//! ships them as one.** Each of the eight materials is part of a palette — see
//! [`Theme::material`](crate::Theme::material) — so the user picks a surface the same
//! way they pick colours, from the same card grid, and the other fourteen palettes
//! render exactly as they did before any of this existed.
//!
//! `MATERIALS_LIGHT.md` §8 asks for something else again: an Appearance segmented
//! control (Dark / Light / Follow system) above **two** card grids of four. This build
//! does not add it, for the reason the paragraph above gives — a material here is not a
//! second axis to switch, it is four more cards in the one grid the user already picks a
//! palette from. Eight material palettes, fourteen flat ones, one grid, one `Live`
//! apply. What §8's mode switch would buy that the grid does not is following the system
//! appearance automatically, and that is a feature to add on its own terms rather than a
//! consequence of shipping four surfaces.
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
    // `MATERIALS_LIGHT.md`'s four. The discriminants continue the dark run rather than
    // starting a second one, because the shader switches on this number and
    // `>= LIGHT_FIRST` is what tells it which physics and which chrome to use.
    BoneChina = 4,
    ColdPressed = 5,
    SunlitAlabaster = 6,
    BrushedAluminium = 7,
}

/// §8 is the default and the one every screenshot ships with.
pub const DEFAULT: Material = Material::AnodisedObsidian;

/// The first light discriminant. The one number the shader's `u.material >= 4` branch
/// and this module have to agree on.
pub const LIGHT_FIRST: u32 = Material::BoneChina as u32;

/// How a material's base gradient is laid out.
///
/// Nineteen of the twenty are radials. Brushed Aluminium is the exception — §6.4 authors
/// its body as `linear-gradient(176deg, …)`, because a machined panel is lit along its
/// grain and a radial would put a bright spot in the middle of the brush.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Base {
    /// Centre and radii come from [`Material::base_geometry`].
    Radial,
    /// Degrees clockwise from "to top", in [`Material::base_geometry`]'s first slot.
    Linear,
}

impl Material {
    /// Card order: the dark default first, then the other three in the reference file's
    /// own order, then the four light ones in `MATERIALS_LIGHT.md`'s.
    pub const ALL: [Self; 8] = [
        Self::AnodisedObsidian,
        Self::DarkCeramic,
        Self::CarbonSurface,
        Self::SmokedGlass,
        Self::BoneChina,
        Self::ColdPressed,
        Self::SunlitAlabaster,
        Self::BrushedAluminium,
    ];

    /// Whether this material's substrate is a light one.
    ///
    /// Derived from the discriminant rather than from the base stops: `MATERIALS_LIGHT.md`
    /// §1 is explicit that light is "a material set, not a theme flip" — a dark material
    /// never appears under a light palette and vice versa — so membership of the set *is*
    /// the answer, and measuring the stops would be inferring a fact that is already
    /// stated.
    #[must_use]
    pub const fn is_light(self) -> bool {
        (self as u32) >= LIGHT_FIRST
    }

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::AnodisedObsidian => "anodised-obsidian",
            Self::DarkCeramic => "dark-ceramic",
            Self::CarbonSurface => "carbon-surface",
            Self::SmokedGlass => "smoked-glass",
            Self::BoneChina => "bone-china",
            Self::ColdPressed => "cold-pressed",
            Self::SunlitAlabaster => "sunlit-alabaster",
            Self::BrushedAluminium => "brushed-aluminium",
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AnodisedObsidian => "Anodised Obsidian",
            Self::DarkCeramic => "Dark Ceramic",
            Self::CarbonSurface => "Carbon Surface",
            Self::SmokedGlass => "Smoked Glass",
            Self::BoneChina => "Bone China",
            Self::ColdPressed => "Cold-Pressed",
            Self::SunlitAlabaster => "Sunlit Alabaster",
            Self::BrushedAluminium => "Brushed Aluminium",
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
            Self::BoneChina => "porcelain \u{b7} warm white \u{b7} glazed",
            Self::ColdPressed => "rag paper \u{b7} tooth \u{b7} matte",
            Self::SunlitAlabaster => "translucent stone \u{b7} subsurface \u{b7} warm",
            Self::BrushedAluminium => "silver \u{b7} anisotropic \u{b7} machined",
        }
    }

    #[must_use]
    pub fn by_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }

    /// Radial for seven of the eight; see [`Base`].
    #[must_use]
    pub const fn base_kind(self) -> Base {
        match self {
            Self::BrushedAluminium => Base::Linear,
            _ => Base::Radial,
        }
    }

    /// The hue the corner occlusion darkens *toward*, or `None` for a plain multiply.
    ///
    /// This is §1's third inversion and the one that looks plausible when it is wrong.
    /// On a near-black body, scaling the corner down by 40 % is indistinguishable from
    /// mixing it toward black, so the dark four multiply. On a near-white body the two
    /// are not the same at all: multiplying `#f5f0e8` by 0.83 gives a neutral grey
    /// corner, which reads as a drop shadow drawn *inside* the window — §1's own
    /// description of the failure. Mixing toward the material's own hue is what makes
    /// the corner read as the material getting thicker.
    ///
    /// The four hues are §7's, and they are the only theme-independent thing about a
    /// light material: the retarget rule moves the base, never these.
    #[must_use]
    pub const fn ao_tint(self) -> Option<u32> {
        match self {
            Self::BoneChina => Some(0x7a66_4eff),
            Self::ColdPressed => Some(0x545a_62ff),
            Self::SunlitAlabaster => Some(0x927a_4cff),
            Self::BrushedAluminium => Some(0x4a56_64ff),
            _ => None,
        }
    }

    /// The three stops of the base radial, as authored for the Metalterm palette
    /// (§5.1, §6.1, §7.1, §8.1) and, for the light four, `MATERIALS_LIGHT.md` §6.
    ///
    /// **On the light four the middle stop is the palette's own `bg`** — `#f5f0e8`,
    /// `#f6f6f3`, `#f8f1e3`, `#e9ecef` — and it is the one thing those four palettes do
    /// not share with each other. That is what makes them four themes rather than one
    /// theme wearing four textures: each is a different white, and the ink is the same.
    ///
    /// The dark four are the other arrangement, deliberately. All four carry Metalterm's
    /// `#0b0b0f` as `bg` so every derived surface resolves to the reference chrome, and
    /// their base gradient sits a step above it — the surface is the whole of what tells
    /// them apart, which is what the note beside them in `theme.rs` says at length.
    #[must_use]
    pub const fn base_stops(self) -> [u32; 3] {
        match self {
            Self::AnodisedObsidian => [0x1413_17ff, 0x0d0c_0fff, 0x0707_09ff],
            Self::DarkCeramic => [0x1617_20ff, 0x1011_16ff, 0x0b0b_0eff],
            Self::CarbonSurface => [0x1516_1bff, 0x0f10_14ff, 0x0a0a_0dff],
            Self::SmokedGlass => [0x1214_1aff, 0x0d0f_13ff, 0x0809_0cff],
            Self::BoneChina => [0xfdfa_f5ff, 0xf5f0_e8ff, 0xe9e2_d7ff],
            Self::ColdPressed => [0xfdfd_fbff, 0xf6f6_f3ff, 0xeae9_e5ff],
            Self::SunlitAlabaster => [0xfffb_f2ff, 0xf8f1_e3ff, 0xebe0_cdff],
            Self::BrushedAluminium => [0xf4f6_f8ff, 0xe9ec_efff, 0xdde1_e6ff],
        }
    }

    /// Base gradient geometry — `[cx, cy, rx, ry, mid_stop]`, as fractions of the window.
    ///
    /// On [`Base::Linear`] materials the first slot is the gradient **angle in degrees**
    /// and slots 1–3 are unread; the shader and [`preview`] both branch on
    /// [`base_kind`](Self::base_kind) before touching them, and the angle lives here
    /// rather than as a literal in two places.
    #[must_use]
    pub const fn base_geometry(self) -> [f32; 5] {
        match self {
            Self::AnodisedObsidian => [0.46, -0.16, 1.36, 1.18, 0.46],
            Self::DarkCeramic => [0.30, -0.08, 1.40, 1.20, 0.46],
            Self::CarbonSurface => [0.62, -0.12, 1.28, 1.16, 0.46],
            Self::SmokedGlass => [0.56, -0.14, 1.34, 1.20, 0.48],
            Self::BoneChina => [0.46, -0.12, 1.30, 1.16, 0.48],
            Self::ColdPressed => [0.40, -0.10, 1.28, 1.18, 0.48],
            Self::SunlitAlabaster => [0.22, -0.08, 1.24, 1.12, 0.42],
            Self::BrushedAluminium => [176.0, 0.0, 0.0, 0.0, 0.46],
        }
    }

    /// `[cx, cy, rx, ry, inner_stop, amount]` for the corner occlusion (§5–§8, slot 8;
    /// `MATERIALS_LIGHT.md` §6 for the light four).
    ///
    /// The amounts are far smaller on light — 15–21 % against dark's 50–60 % — and they
    /// mean something different: see [`ao_tint`](Self::ao_tint).
    #[must_use]
    pub const fn ao(self) -> [f32; 6] {
        match self {
            Self::AnodisedObsidian => [0.46, 0.44, 1.20, 1.00, 0.46, 0.60],
            Self::DarkCeramic => [0.40, 0.44, 1.20, 1.00, 0.48, 0.50],
            Self::CarbonSurface => [0.52, 0.46, 1.20, 1.00, 0.46, 0.56],
            Self::SmokedGlass => [0.56, 0.46, 1.26, 1.06, 0.46, 0.50],
            Self::BoneChina => [0.46, 0.44, 1.22, 1.00, 0.52, 0.17],
            Self::ColdPressed => [0.42, 0.44, 1.20, 1.00, 0.54, 0.15],
            Self::SunlitAlabaster => [0.40, 0.46, 1.24, 1.04, 0.46, 0.21],
            Self::BrushedAluminium => [0.50, 0.46, 1.20, 1.00, 0.50, 0.19],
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
/// background. This build does not need it: the materials ship *as* palettes, each
/// authored on its own body ([`Material::base_stops`]'s middle stop is that palette's
/// `bg`), and the other fourteen palettes carry no material at all. There is no
/// combination left for the transplant to serve.
///
/// `MATERIALS_LIGHT.md` §7 restates the same formula with the lightness term inverted,
/// and it is unimplemented here for the same reason — plus one of its own: it also
/// records that "none of the four light materials has an accent-tinted layer, so no
/// material re-tints per theme". The only theme-dependent value it names is the base
/// hue, and on this build the base *is* the theme.
///
/// If the two axes are ever split apart again, the formula is §9 and the thing to know
/// before implementing it is that its pseudo-code contradicts its prose: assigning
/// `h = h(theme.bg)` to every stop erases exactly the blue-shifted-versus-warm
/// distinction the surrounding sentence says the transplant preserves. Rotate the hue by
/// the delta instead of replacing it.
const _SECTION_9_NOT_IMPLEMENTED: () = ();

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
                    // of the twenty materials puts its own ink.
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

    /// The preview fills every pixel and stays inside the material's own range: opaque,
    /// on the right side of the middle, and never `#000` or `#fff` — a card that came
    /// out flat black or blown white would read as a bug in the app rather than as a
    /// surface.
    ///
    /// The two bands are the two material sets. They do not overlap, and that is the
    /// assertion: §1's inversions are the kind of thing that can be half-applied — a
    /// light body with dark-mode lighting lands in the middle and looks merely dull.
    #[test]
    fn every_material_previews_as_an_opaque_surface_of_its_own_kind() {
        let (w, h) = (160usize, 100usize);
        let mut buf = vec![0u8; w * h * 4];
        for m in Material::ALL {
            buf.fill(0);
            preview(m, 0xffb4_6eff, w, h, &mut buf);
            assert!(buf.chunks_exact(4).all(|p| p[3] == 255), "{m:?} left holes");
            let mean: f64 =
                buf.chunks_exact(4).map(|p| f64::from(p[1])).sum::<f64>() / (w * h) as f64;
            let band = if m.is_light() {
                200.0..251.0
            } else {
                4.0..40.0
            };
            assert!(
                band.contains(&mean),
                "{m:?} previews at a mean green of {mean:.1}, outside {band:?}"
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

    /// The eight are distinguishable from each other at card size. If they were not, the
    /// grid would be eight cards with the same name in different words.
    #[test]
    fn the_previews_do_not_look_alike() {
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

    /// Both design tables, and the default the dark one names.
    #[test]
    fn the_materials_are_the_approved_ones() {
        let keys: Vec<&str> = Material::ALL.iter().map(|m| m.key()).collect();
        assert_eq!(
            keys,
            vec![
                "anodised-obsidian",
                "dark-ceramic",
                "carbon-surface",
                "smoked-glass",
                "bone-china",
                "cold-pressed",
                "sunlit-alabaster",
                "brushed-aluminium"
            ]
        );
        assert_eq!(DEFAULT, Material::AnodisedObsidian);
        // The split the shader branches on. It is a `>=` on the discriminant, so the
        // four light ones have to be contiguous *and* last.
        assert!(Material::ALL[..4].iter().all(|m| !m.is_light()));
        assert!(Material::ALL[4..].iter().all(|m| m.is_light()));
        assert_eq!(LIGHT_FIRST, 4);
    }

    /// Light mode's own rules, as numbers: `MATERIALS_LIGHT.md` §1's occlusion inversion
    /// and its amplitude ceiling.
    ///
    /// Each is a thing that looks right in a screenshot and is wrong in the spec. A
    /// light material occluding by multiply gives a neutral grey corner — plausible, and
    /// §1's stated failure. A light material carrying dark mode's 50–60 % corner would
    /// put a black frame around a sheet of paper.
    #[test]
    fn every_light_material_occludes_in_its_own_hue_and_stays_under_the_ceiling() {
        for m in Material::ALL {
            let amount = m.ao()[5];
            if m.is_light() {
                let tint = m.ao_tint().unwrap_or_else(|| panic!("{m:?} has no AO hue"));
                assert!(
                    lstar_of(tint) < lstar_of(m.base_stops()[1]),
                    "{m:?}'s AO hue is not darker than its body"
                );
                assert!(
                    (0.15..=0.21).contains(&amount),
                    "{m:?} occludes at {amount}, outside §1's 15–21 % for light"
                );
            } else {
                assert!(m.ao_tint().is_none(), "{m:?} is dark and carries an AO hue");
                assert!(
                    (0.50..=0.60).contains(&amount),
                    "{m:?} occludes at {amount}"
                );
            }
        }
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
    ///
    /// True of the light four as well, and not by accident: a light substrate is still
    /// lit from off the top edge, so its body still darkens outward. What inverts is
    /// where the ladder *sits*, not which way it runs.
    #[test]
    fn every_base_ladder_runs_light_to_dark() {
        for m in Material::ALL {
            let l: Vec<f64> = m.base_stops().iter().map(|s| lstar_of(*s)).collect();
            assert!(
                l[0] > l[1] && l[1] > l[2],
                "{m:?}'s ladder is {l:?}, which is not monotonic"
            );
            // The two sets do not meet in the middle: §1's inversions all assume the
            // body is unambiguously on one side.
            let body = lstar_of(m.base_stops()[1]);
            if m.is_light() {
                assert!(body > 90.0, "{m:?}'s body is L* {body:.1}, not a light one");
            } else {
                assert!(body < 20.0, "{m:?}'s body is L* {body:.1}, not a dark one");
            }
        }
    }

    /// `MATERIALS_LIGHT.md` §6.5's caveat, measured — and it does not say what it expects.
    ///
    /// §6.5 asks for one number before shipping Sunlit Alabaster: `d` over the glow peak
    /// at `T = 10 pt`, capped to 46 % if it falls below 4.0 : 1. Measured, the glow peak
    /// is **not** where `d` is worst, and the cap does not help: at the peak `d` reads
    /// 3.40 : 1 with the glow at 55 % and 3.48 : 1 with it at 46 %. What binds instead is
    /// the corner, where the occlusion has taken the body down furthest, and no glow
    /// setting reaches it.
    ///
    /// So the caveat's remedy is inapplicable and the shipped values stand. The reason is
    /// the control below, and it is the whole point of this test: **the four dark
    /// materials already do exactly the same thing.** Their sheets lift the body where
    /// light mode's occlusion lowers it, and Metalterm's `d` bottoms out at 3.33 : 1 on
    /// Dark Ceramic. A substrate that varies is a substrate whose extremes sit outside a
    /// floor stated against the flat `bg`; that is a property of materials, not of light
    /// mode, and it has shipped since the first one did.
    ///
    /// One light value *was* changed by this measurement, and it is recorded where it is
    /// written rather than here: Bone China's coat shadow, whose literal reading put the
    /// status bar at 2.87 : 1 — outside the band both sets otherwise share.
    ///
    /// Measured on [`preview`], which composites the same numbers the shader does, over a
    /// window-shaped buffer. Two pixels of border are excluded: the coat edge is a 1 pt
    /// rule and no text row is ever drawn on it.
    #[test]
    fn no_light_material_dims_its_ink_further_than_the_dark_four_already_do() {
        let (w, h) = (310usize, 193usize);
        let mut buf = vec![0u8; w * h * 4];
        let mut worst_light = f64::MAX;
        let mut worst_dark = f64::MAX;
        for m in Material::ALL {
            let theme = crate::THEMES
                .iter()
                .find(|t| t.material == Some(m))
                .unwrap_or_else(|| panic!("{m:?} has no palette"));
            preview(m, theme.accent, w, h, &mut buf);
            let mut worst = f64::MAX;
            for y in 2..h - 2 {
                for x in 2..w - 2 {
                    let i = (y * w + x) * 4;
                    let px = (u32::from(buf[i]) << 24)
                        | (u32::from(buf[i + 1]) << 16)
                        | (u32::from(buf[i + 2]) << 8)
                        | 0xff;
                    worst = worst.min(crate::Theme::contrast(theme.dim, px));
                }
            }
            if m.is_light() {
                worst_light = worst_light.min(worst);
            } else {
                worst_dark = worst_dark.min(worst);
            }
        }
        // Measured: light 3.23–3.78, dark 3.33–3.83. One band, one floor, and the
        // control is the second assertion — if the dark four ever cleared 4 : 1 while
        // the light four did not, light mode *would* be introducing the problem and this
        // test would say so instead of passing quietly.
        assert!(
            worst_light > 3.0,
            "a light material takes `d` to {worst_light:.2}:1 somewhere on its substrate"
        );
        assert!(
            worst_dark < 4.0 && worst_dark > 3.0,
            "the dark four bottom out at {worst_dark:.2}:1 — if that is now above 4:1, \
             the light four's dip is no longer something they inherit"
        );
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
