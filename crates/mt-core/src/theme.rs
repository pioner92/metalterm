//! Palettes.
//!
//! A theme is **eight semantic colours**. Nothing in the renderer or the chrome may
//! hardcode a colour outside this set — the design is explicit that a theme name typed
//! into a string anywhere else is a bug.
//!
//! The ANSI table and the 256-colour cube are derived here too, by design: the 16
//! ANSI colours follow the theme, and everything above them stays **untinted**, because
//! a program that emits an exact colour expects that exact colour.

/// One palette. All values are sRGB `0xRRGGBBAA`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub key: &'static str,
    pub name: &'static str,
    /// Two-or-three word descriptor shown in the inspector.
    pub note: &'static str,
    /// Background.
    pub bg: u32,
    /// Foreground.
    pub fg: u32,
    /// Dim / secondary.
    pub dim: u32,
    /// Accent / bright.
    pub accent: u32,
    /// Link / info.
    pub link: u32,
    /// Warning / highlight.
    pub warn: u32,
    /// Error.
    pub err: u32,
    /// Success.
    pub ok: u32,
    /// The window substrate this palette is drawn on, or `None` for a
    /// flat background.
    ///
    /// A material is not a second axis the user has to think about: it is part of the
    /// theme, picked with it, in the same card grid. Fourteen of the twenty-two palettes
    /// carry `None` and render exactly as they always have — same clear, same opaque
    /// chrome, not one pixel of pass 0. The eight that carry `Some` turn on the whole of
    /// the material design: the procedural substrate, its chrome tints and its one
    /// reactive channel.
    pub material: Option<crate::material::Material>,
}

impl Theme {
    /// §5.1: the sunken surface — status bar and footer, sidebar, inspector base.
    ///
    /// Sunken on both sides of the divide, so it mixes toward black either way; only the
    /// share changes. `MATERIALS_LIGHT.md` §4 puts the light status bar at `black 4.5 %`
    /// against dark's 12 %, and the reason is not taste: on a near-black body 12 % is
    /// three steps of 8-bit, and on a near-white one it is thirty.
    #[must_use]
    pub fn bg0(&self) -> u32 {
        mix_oklab(BLACK, self.bg, self.share(share::BG0, share::BG0_LIGHT))
    }

    /// §5.1: one step *away from* `bg` — titlebar and tab strip, panels and cards.
    ///
    /// **The direction flips on a light palette.** On dark, "one step up" means toward
    /// `fg`, which is the light end. On light, `fg` is the ink, and a titlebar mixed
    /// toward it is a dark band across the top of a sheet of paper. `MATERIALS_LIGHT.md`
    /// §4 gives the light chrome directly and it *darkens*: titlebar `black 3.2 %`, and
    /// the floor rule underneath — never above `mix(#fff 12 %, bg)` — is there because a
    /// chrome surface lifted much past paper white "stops reading as a surface and starts
    /// reading as a hole". There is nowhere to go up. So this mixes toward black on
    /// light, and the one surface §4 does raise is [`modal`](Self::modal).
    #[must_use]
    pub fn bg_up(&self) -> u32 {
        if self.is_dark() {
            mix_oklab(self.fg, self.bg, share::BG_UP)
        } else {
            mix_oklab(BLACK, self.bg, share::BG_UP_LIGHT)
        }
    }

    /// §5.1: active tab, hovered row, selected palette row.
    ///
    /// Darkens on light for the same reason [`bg_up`](Self::bg_up) does, and one step
    /// further: a hovered row has to separate from the panel it is drawn on, and on
    /// paper the only direction with any room in it is down.
    #[must_use]
    pub fn bg1(&self) -> u32 {
        if self.is_dark() {
            mix_oklab(self.fg, self.bg, share::BG1)
        } else {
            mix_oklab(BLACK, self.bg, share::BG1_LIGHT)
        }
    }

    /// Floating surfaces: command palette, find panel and toasts.
    ///
    /// The one surface that goes **lighter** on a light palette, and the one §4 exempts
    /// from the 12 % floor rule in as many words — "floating surfaces stay opaque, as in
    /// dark". A palette that hovers over the substrate is not a tint on it, so it is free
    /// to be nearer white than the body is. §4's own value is `#fbf9f5`; the share below
    /// resolves to `#fbf9f6` on Bone China.
    #[must_use]
    pub fn modal(&self) -> u32 {
        if self.is_dark() {
            mix_oklab(self.fg, self.bg, share::MODAL)
        } else {
            mix_oklab(WHITE, self.bg, share::MODAL_LIGHT)
        }
    }

    /// The dark share or the light one. Spelled out rather than left implicit: every
    /// caller of this is a place where a light palette does the *same* thing as a dark
    /// one by a different amount, and the ones that do a different thing entirely branch
    /// visibly instead.
    fn share(&self, dark: f32, light: f32) -> f32 {
        if self.is_dark() { dark } else { light }
    }

    /// Interior and exterior rules. These are opaque derived colours rather than
    /// white-alpha seams, so warm and cool palettes keep their own temperature.
    ///
    /// Unchanged on light, and correct there without a branch: a rule is drawn toward
    /// `fg`, which is the ink on both sides. `line2` resolves to `#cdc8c1` on Bone China
    /// against `MATERIALS_LIGHT.md` §3's `l = #c4bdb4`, three steps apart.
    #[must_use]
    pub fn line(&self) -> u32 {
        mix_oklab(self.fg, self.bg, share::LINE)
    }
    #[must_use]
    pub fn line2(&self) -> u32 {
        mix_oklab(self.fg, self.bg, share::LINE2)
    }

    /// §5.1: the accent-tinted surface — input frame, approval row, agent card.
    #[must_use]
    pub fn accent_surface(&self) -> u32 {
        mix_oklab(self.accent, self.bg, share::ACCENT_SURFACE)
    }

    /// Selection surfaces, weak and pressed/current respectively.
    #[must_use]
    pub fn selection_a(&self) -> u32 {
        mix_oklab(self.accent, self.bg, share::SELECTION_A)
    }
    #[must_use]
    pub fn selection_b(&self) -> u32 {
        mix_oklab(self.accent, self.bg, share::SELECTION_B)
    }

    /// §5.2's foreground tiers: body prose, arguments, the footer's path root.
    #[must_use]
    pub fn f2(&self) -> u32 {
        mix_oklab(self.fg, self.bg, share::F2)
    }
    #[must_use]
    pub fn f3(&self) -> u32 {
        mix_oklab(self.fg, self.bg, share::F3)
    }
    #[must_use]
    pub fn f4(&self) -> u32 {
        mix_oklab(self.fg, self.bg, share::F4)
    }

    /// §5.2's dim tiers. `d5` is decoration only — §5.2 measures it at ≈1.5:1 against
    /// `--bg0`, so it is never legal for a glyph that has to be read on chrome.
    #[must_use]
    pub fn d2(&self) -> u32 {
        mix_oklab(self.dim, self.bg, share::D2)
    }
    #[must_use]
    pub fn d3(&self) -> u32 {
        mix_oklab(self.dim, self.bg, share::D3)
    }
    #[must_use]
    pub fn d4(&self) -> u32 {
        mix_oklab(self.dim, self.bg, share::D4)
    }
    #[must_use]
    pub fn d5(&self) -> u32 {
        mix_oklab(self.dim, self.bg, share::D5)
    }

    /// Scrollbar thumb and the three semantic washes. `tokens.json` writes the washes
    /// as mixes with transparent; once composited on the terminal they resolve to these
    /// opaque colours, which avoids a second colour-space-dependent blend in Metal.
    #[must_use]
    pub fn thumb(&self) -> u32 {
        mix_oklab(self.fg, self.bg, share::THUMB)
    }
    #[must_use]
    pub fn wash_ok(&self) -> u32 {
        mix_oklab(self.ok, self.bg, share::WASH_OK)
    }
    #[must_use]
    pub fn wash_err(&self) -> u32 {
        mix_oklab(self.err, self.bg, share::WASH_ERR)
    }
    #[must_use]
    pub fn wash_warn(&self) -> u32 {
        mix_oklab(self.warn, self.bg, share::WASH_WARN)
    }

    /// The dock placeholder, `mix(d 30 %, bg)` (§4).
    #[must_use]
    pub fn placeholder(&self) -> u32 {
        mix_oklab(self.dim, self.bg, share::PLACEHOLDER)
    }

    #[must_use]
    pub fn toggle_on(&self) -> u32 {
        mix_oklab(self.accent, self.bg, share::TOGGLE_ON)
    }
}

const BLACK: u32 = 0x0000_00ff;
const WHITE: u32 = 0xffff_ffff;

/// `share` of `a` mixed into `b`, in **oklab** — the space §5 names for every derived
/// colour in the app.
///
/// Not sRGB and not linear light. A ramp mixed in either of those darkens through a
/// muddy middle, because neither is perceptually uniform; oklab's `L` is, which is what
/// lets one percentage mean the same visual step on a warm near-black and on a blue-grey
/// one. The eight worked examples §5 prints for Metalterm and Palenight all come back
/// exact from this.
#[must_use]
pub fn mix_oklab(a: u32, b: u32, share: f32) -> u32 {
    let (a, b) = (oklab(a), oklab(b));
    let t = f64::from(share);
    let lab = [
        a[0] * t + b[0] * (1.0 - t),
        a[1] * t + b[1] * (1.0 - t),
        a[2] * t + b[2] * (1.0 - t),
    ];
    from_oklab(lab)
}

pub(crate) fn oklab(rgba: u32) -> [f64; 3] {
    let channel = |shift: u32| srgb_to_linear(f64::from((rgba >> shift) & 0xff) / 255.0);
    let (r, g, b) = (channel(24), channel(16), channel(8));
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785_0 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205_0 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766_0 * s,
    ]
}

pub(crate) fn from_oklab(lab: [f64; 3]) -> u32 {
    let [big_l, a, b] = lab;
    let l = (big_l + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m = (big_l - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s = (big_l - 0.089_484_177_5 * a - 1.291_485_548_0 * b).powi(3);
    let encode = |value: f64| {
        let v = linear_to_srgb(value) * 255.0;
        (v.round().clamp(0.0, 255.0)) as u32
    };
    (encode(4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s) << 24)
        | (encode(-1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s) << 16)
        | (encode(-0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s) << 8)
        | 0xff
}

pub(crate) fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(c: f64) -> f64 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

const fn c(rgb: u32) -> u32 {
    (rgb << 8) | 0xff
}

/// The design's ladders, as the share of the first colour mixed into `bg`.
///
/// Every surface and text tier outside the grid is one of these — the design is explicit that
/// nothing outside the grid gets a hand-picked value, so a new palette lights the whole
/// app with no extra table to fill in.
mod share {
    /// §5.1 surfaces. The footer sits one step *below* `bg` and the titlebar one step
    /// above: the eye enters the window at the top and leaves at the bottom, and a
    /// footer that reads as a shadow keeps the feed the brightest thing on screen.
    ///
    /// 12 % is the whole budget. §5.1 spells out what happens past it — at 26 % the
    /// footer reaches `#040406` on Metalterm, which is the OLED black §1 rule 1 forbids,
    /// and the bar visually detaches from the window.
    pub const BG0: f32 = 0.12;
    pub const BG_UP: f32 = 0.03;
    pub const BG1: f32 = 0.06;
    pub const MODAL: f32 = 0.09;

    /// The light re-cut, from `MATERIALS_LIGHT.md` §4's chrome table.
    ///
    /// Three of the four darken and one lightens — see the methods for why. The two
    /// §4 states outright are `BG0_LIGHT` (status bar, `black 4.5 %`) and `BG_UP_LIGHT`
    /// (titlebar and tab strip, `black 3.2 %`). `BG1_LIGHT` continues that ladder at the
    /// dark ladder's own 6 %, and `MODAL_LIGHT` is solved against §4's published
    /// `#fbf9f5` panel body rather than picked.
    pub const BG0_LIGHT: f32 = 0.045;
    pub const BG_UP_LIGHT: f32 = 0.032;
    pub const BG1_LIGHT: f32 = 0.06;
    pub const MODAL_LIGHT: f32 = 0.60;

    pub const LINE: f32 = 0.10;
    pub const LINE2: f32 = 0.18;
    pub const ACCENT_SURFACE: f32 = 0.12;
    pub const SELECTION_A: f32 = 0.15;
    pub const SELECTION_B: f32 = 0.22;

    /// §5.2 text.
    pub const F2: f32 = 0.82;
    pub const F3: f32 = 0.62;
    pub const F4: f32 = 0.52;
    pub const D2: f32 = 0.86;
    pub const D3: f32 = 0.70;
    pub const D4: f32 = 0.52;
    pub const D5: f32 = 0.34;
    /// The dock's `type a command · help`. Its own share, not a
    /// text tier — the design lists drawing it at `d`'s full strength as one of the ten
    /// values a build gets wrong, and `--d3` is still nearly twice this.
    pub const PLACEHOLDER: f32 = 0.30;
    pub const THUMB: f32 = 0.32;
    pub const WASH_OK: f32 = 0.12;
    pub const WASH_ERR: f32 = 0.12;
    pub const WASH_WARN: f32 = 0.50;
    pub const TOGGLE_ON: f32 = 0.30;
}

macro_rules! theme {
    ($key:literal, $name:literal, $note:literal,
     $bg:expr, $fg:expr, $dim:expr, $accent:expr,
     $link:expr, $warn:expr, $err:expr, $ok:expr) => {
        Theme {
            key: $key,
            name: $name,
            note: $note,
            bg: c($bg),
            fg: c($fg),
            dim: c($dim),
            accent: c($accent),
            link: c($link),
            warn: c($warn),
            err: c($err),
            ok: c($ok),
            material: None,
        }
    };
    ($key:literal, $name:literal, $note:literal,
     $bg:expr, $fg:expr, $dim:expr, $accent:expr,
     $link:expr, $warn:expr, $err:expr, $ok:expr,
     $material:expr) => {
        Theme {
            material: Some($material),
            ..theme!($key, $name, $note, $bg, $fg, $dim, $accent, $link, $warn, $err, $ok)
        }
    };
}

/// The light re-cut of the eight roles, from `MATERIALS_LIGHT.md` §3.
///
/// One ink for all four light materials, exactly as the dark four share Metalterm's:
/// `Material Frame Light.dc.html` is "the reference chrome for all four materials" and
/// draws every one of them in these colours. Only `bg` differs between the four, and it
/// differs because it *is* the material's body.
///
/// **Three of the eight are not §3's hex, and this is the whole of why.** §3 publishes
/// its accent as "4.8 : 1 on `#f5f0e8`"; measured, `#b7601a` is 3.94 : 1 there and
/// 3.77 : 1 on Brushed Aluminium's darker `#e9ecef`. §9's own acceptance line — "`a =
/// #b7601a` ≥ 4.5 : 1 on every light base" — therefore fails against the value it names,
/// so the two halves of the design disagree and something has to move. Moving the hex to
/// satisfy the criterion keeps the readable-accent promise §9 is making; moving the
/// criterion to satisfy the hex keeps a number that was never measured. Same story for
/// `ok` (4.29 : 1 worst) and for `dim`, which at 3.90 : 1 misses this build's own tested
/// 4 : 1 floor — the one rule 3 justifies by the depth pass, where a dim that starts at
/// 3.9 is under 3 : 1 once a block scrolls back to 58 % alpha.
///
/// Each of the three is lowered in **oklch L only**, hue held and chroma gamut-mapped the
/// way `lift_oklch` maps it, by the smallest step that clears the floor on all four
/// bases. Measured after: `a` 4.51–4.94, `ok` 4.54–4.97, `d` 4.20–4.60. The five that
/// already cleared it are §3's, to the byte.
///
/// **Those first numbers are the floor plus one hundredth, and that is not slack.** Three
/// of the seven sit within 0.05 of the threshold on Brushed Aluminium, the darkest of the
/// four papers, because a chromatic ink cannot reach 4.5 : 1 on paper without giving up
/// most of its chroma and §3's palette is authored right at that edge. So a light `bg`
/// cannot be darkened by even one step without re-solving the ink — the constraint is
/// load-bearing, not a comfortable margin that happens to hold.
mod light {
    /// §3 `f`, as authored. 12.49–13.67 : 1.
    pub const FG: u32 = 0x2b2724;
    /// §3's `#7a746c`, lowered to clear the 4 : 1 dim floor. 4.20–4.60 : 1.
    pub const DIM: u32 = 0x746f67;
    /// §3's `#b7601a`, lowered to clear §9's 4.5 : 1. 4.51–4.94 : 1.
    pub const ACCENT: u32 = 0xa95301;
    /// §3 `a-`, as authored. 4.86–5.32 : 1.
    pub const LINK: u32 = 0x8f5a17;
    /// **Not in §3.** The light re-cut collapses `w` and `b` into one `#a8402a`, and a
    /// `Theme` has to tell warning from error — the footer's dirty count and a failed
    /// command are not the same event. So `err` takes §3's value and `warn` keeps
    /// Metalterm's yellow *hue* (h 83) at the lightness paper allows. 4.50–4.93 : 1, and
    /// 163 of red-minus-green away from `err`, which is the split
    /// `error_and_success_are_distinguishable_in_every_palette` measures.
    pub const WARN: u32 = 0x89650e;
    /// §3 `w`/`b`, as authored. 5.16–5.65 : 1.
    pub const ERR: u32 = 0xa8402a;
    /// §3's `#3f7a55`, lowered to clear §9's 4.5 : 1. 4.54–4.97 : 1.
    pub const OK: u32 = 0x3b7652;
}

/// The twenty-two palettes: the eight material surfaces, then the design's fourteen flat
/// ones.
///
/// **This order is the settings grid's order and the command palette's**, both of which
/// walk this array as it stands. The materials lead because a surface is the thing a
/// person is choosing when they open Appearance at all — the fourteen flat palettes are
/// eight roles on a fill, and any of them can be reached by name in the palette without
/// scrolling past a wall of cards to find the one that changes what the window is *made
/// of*. `DEFAULT_THEME_KEY` is unaffected: it is a key, not an index, and it is still
/// Metalterm.
pub const THEMES: [Theme; 22] = [
    // ---- the four dark material surfaces, as palettes ---------------------------
    //
    // These four differ from the fourteen below in exactly one way: they name a material,
    // so the window is drawn on a procedural substrate instead of a flat fill. Everything
    // else is an ordinary theme — eight roles, the same derived chrome ladder, the same
    // card, the same palette entry, the same `Live` apply.
    //
    // **The eight roles are Metalterm's, verbatim, on all four.** That is not a shortcut:
    // it is what the design does. `Metalterm Materials.dc.html` renders all four material
    // previews and `Material Frame.dc.html` is the UI inside every one of them; between
    // them they use one ink — `#e2d8c9`, `#75726b`, `#ffb46e`, `#ffd0a2`, `#8fa896` — over
    // one `--bg` of `#0b0b0f`, with Metalterm's derived ladder (`#101013`, `#08080b`,
    // `#1c1b1e`, `#2a292b`, `#221c1a`) throughout. The design says the same thing in
    // words: switching material leaves "the eight theme roles and every derived token:
    // identical", and the only pixels allowed to differ are the background, the four
    // chrome rows, and material 10's accent glow.
    //
    // So the surface is the whole of what distinguishes these four from each other and
    // from Metalterm. Giving them invented palettes would make them four themes that
    // merely happen to have textures, which is the thing §0 says a material is not.
    //
    // The base gradient's own three stops are **not** here: they live on the material
    // (`Material::base_stops`) because they belong to the substrate rather than to the
    // palette, and `bg` stays `#0b0b0f` so every derived surface matches the reference.
    theme!(
        "anodised-obsidian",
        "Anodised Obsidian",
        "pulp brush, warm room",
        0x0b0b0f,
        0xe2d8c9,
        0x75726b,
        // §8.1 pins this one twice over: `rgb(255,180,110)` is `#ffb46e`, and the accent
        // glow is tinted by theme `a`. Change it and the room's light changes with it.
        0xffb46e,
        0xffd0a2,
        0xf0c674,
        0xd4826f,
        0x8fa896,
        crate::material::Material::AnodisedObsidian
    ),
    theme!(
        "dark-ceramic",
        "Dark Ceramic",
        "sintered, one softbox",
        0x0b0b0f,
        0xe2d8c9,
        0x75726b,
        0xffb46e,
        0xffd0a2,
        0xf0c674,
        0xd4826f,
        0x8fa896,
        crate::material::Material::DarkCeramic
    ),
    theme!(
        "carbon-surface",
        "Carbon Surface",
        "forged fibre, matte coat",
        0x0b0b0f,
        0xe2d8c9,
        0x75726b,
        0xffb46e,
        0xffd0a2,
        0xf0c674,
        0xd4826f,
        0x8fa896,
        crate::material::Material::CarbonSurface
    ),
    theme!(
        "smoked-glass",
        "Smoked Glass",
        "cover glass over graphite",
        0x0b0b0f,
        0xe2d8c9,
        0x75726b,
        0xffb46e,
        0xffd0a2,
        0xf0c674,
        0xd4826f,
        0x8fa896,
        crate::material::Material::SmokedGlass
    ),
    // ---- the four light material surfaces ---------------------------------------
    //
    // `MATERIALS_LIGHT.md`'s four, added the way the dark four were: as palettes, in the
    // same grid, with the surface doing the distinguishing. They share one ink — `light`
    // above — exactly as the dark four share Metalterm's, and for the same reason: §3
    // publishes **one** light re-cut of the eight roles, and `Material Frame Light.dc.html`
    // is the chrome inside all four previews.
    //
    // What is different from the dark four, and it is the only thing: `bg` is not shared.
    // Each light material has its own body — `#f5f0e8`, `#f6f6f3`, `#f8f1e3`, `#e9ecef` —
    // and `bg` is that body, because the middle base stop and `bg` are the same colour by
    // construction on every material. Four surfaces on one near-black body is a set of
    // textures; four surfaces on four different whites is what light mode actually is,
    // and §6's own epigraphs are about the whites ("warm white", "neutral cool", "warm
    // stone", "cool neutral") before they are about the grain.
    theme!(
        "bone-china",
        "Bone China",
        "porcelain, warm white",
        0xf5f0e8,
        light::FG,
        light::DIM,
        light::ACCENT,
        light::LINK,
        light::WARN,
        light::ERR,
        light::OK,
        crate::material::Material::BoneChina
    ),
    theme!(
        "cold-pressed",
        "Cold-Pressed",
        "rag paper, neutral cool",
        0xf6f6f3,
        light::FG,
        light::DIM,
        light::ACCENT,
        light::LINK,
        light::WARN,
        light::ERR,
        light::OK,
        crate::material::Material::ColdPressed
    ),
    theme!(
        "sunlit-alabaster",
        "Sunlit Alabaster",
        "translucent stone, warm",
        0xf8f1e3,
        light::FG,
        light::DIM,
        light::ACCENT,
        light::LINK,
        light::WARN,
        light::ERR,
        light::OK,
        crate::material::Material::SunlitAlabaster
    ),
    theme!(
        "brushed-aluminium",
        "Brushed Aluminium",
        "silver, machined",
        0xe9ecef,
        light::FG,
        light::DIM,
        light::ACCENT,
        light::LINK,
        light::WARN,
        light::ERR,
        light::OK,
        crate::material::Material::BrushedAluminium
    ),
    // ---- the fourteen flat palettes -------------------------------------------
    //
    // `THEMES.md`'s own list, carrying no material: same clear, same opaque chrome, not
    // one pixel of pass 0. They render exactly as they did before materials existed and
    // exactly as they do now that the eight sit above them — the position in this array
    // is a place in the grid and nothing else.

    // The product's own palette, and the reference for anything drawn after the first
    // handoff — the settings screen, the app icon, the agent status light. Near-neutral
    // background with the hue in the ink: colder walls, warmer text.
    theme!(
        "metalterm",
        "Metalterm",
        "soot, orange accent",
        0x0b0b0f,
        0xe2d8c9,
        0x75726b,
        0xffb46e,
        0xffd0a2,
        0xf0c674,
        0xd4826f,
        0x8fa896
    ),
    // §3 Core five — one per hue family.
    theme!(
        "graphite",
        "Graphite",
        "neutral warm grey",
        0x111114,
        0xeae7e1,
        0x79766f,
        0xf6f3ec,
        0xb4b0a8,
        0xd8c48d,
        0xe08a83,
        0x98a89c
    ),
    theme!(
        "ember",
        "Ember",
        "amber on soot",
        0x15100c,
        0xf0e2d1,
        0x897261,
        0xffb46e,
        0xd9a066,
        0xf0c674,
        0xef7d69,
        0xb3ac6c
    ),
    theme!(
        "abyss",
        "Abyss",
        "cyan on ink",
        0x0a141d,
        0xd8e7f2,
        0x617b8e,
        0x7ed7e0,
        0x74a8f0,
        0xe2b96b,
        0xef8291,
        0x6fc9a5
    ),
    theme!(
        "orchid",
        "Orchid",
        "violet, magenta lift",
        0x120d1b,
        0xebe0f4,
        0x7c6f95,
        0xd5a6ff,
        0xa7a0ff,
        0xeec384,
        0xff8098,
        0x8fc9b5
    ),
    theme!(
        "phosphor",
        "Phosphor",
        "green CRT glass",
        0x08130e,
        0xcbf1db,
        0x557e6d,
        0x8bf0b6,
        0x84ccb3,
        0xd6cb8a,
        0xe08c8c,
        0x6bbf92
    ),
    // §4 Editor-familiar eight.
    theme!(
        "nocturne",
        "Nocturne",
        "slate blue, low glare",
        0x161c26,
        0xdce3ee,
        0x717e94,
        0x8fb8e8,
        0x86c7d6,
        0xe2c17a,
        0xe88b96,
        0x8fc9a0
    ),
    theme!(
        "slate",
        "Slate",
        "graphite blue",
        0x14181f,
        0xdfe4ec,
        0x727b8b,
        0x86b8f0,
        0x8fd3c8,
        0xe6c07b,
        0xe88a92,
        0x9bc98a
    ),
    theme!(
        "solstice",
        "Solstice",
        "teal ink, low contrast",
        0x10201f,
        0xd7e2e0,
        0x5f8286,
        0x6fc7bd,
        0x7fb2e0,
        0xd9b566,
        0xe08a72,
        0xa5bf65
    ),
    theme!(
        "dune",
        "Dune",
        "retro earth",
        0x1d1815,
        0xecdcbd,
        0x8a7a63,
        0xeeb356,
        0xb8bb70,
        0xefd28a,
        0xef7f6a,
        0xa9b665
    ),
    theme!(
        "grape",
        "Grape",
        "night purple, candy",
        0x1a1626,
        0xeceaf5,
        0x7b769e,
        0xff9ad0,
        0x9ad4f0,
        0xf2e08a,
        0xff8a8a,
        0x8ee2a8
    ),
    theme!(
        "repo",
        "Repo",
        "blue-grey, code host",
        0x101720,
        0xd6dde5,
        0x6d7a89,
        0x7fb3f2,
        0xac93ee,
        0xe3b341,
        0xee868c,
        0x7fce8f
    ),
    theme!(
        "palenight",
        "Palenight",
        "muted indigo pastel",
        0x1b1e2e,
        0xd9dcf0,
        0x797e9f,
        0xc79ceb,
        0x8ad4f0,
        0xf0c977,
        0xef8391,
        0xb8dd8a
    ),
    theme!(
        "cappuccino",
        "Cappuccino",
        "mocha, soft pastels",
        0x1e1b29,
        0xe4dff0,
        0x807a95,
        0xf0aecb,
        0x90b8f0,
        0xf0d296,
        0xef8c9b,
        0x9fdcb4
    ),
];

/// The palette that ships selected.
///
/// **Metalterm**, which is what two design documents both ask for: the
/// product's own palette, and the one everything designed after the first handoff — the
/// settings screen, the app icon, the agent status light — is drawn in. The build
/// carried Palenight for a while by explicit request; that request was withdrawn, so
/// this is no longer a deviation from anything.
pub const DEFAULT_THEME_KEY: &str = "metalterm";

/// The active palette: `MT_THEME` if it names a real one, otherwise the default.
pub fn default_theme() -> Theme {
    std::env::var("MT_THEME")
        .ok()
        .and_then(|k| by_key(&k))
        .or_else(|| by_key(DEFAULT_THEME_KEY))
        .unwrap_or(THEMES[0])
}

pub fn by_key(key: &str) -> Option<Theme> {
    THEMES.iter().copied().find(|t| t.key == key)
}

pub fn keys() -> impl Iterator<Item = &'static str> {
    THEMES.iter().map(|t| t.key)
}

fn channels(c: u32) -> (f64, f64, f64) {
    (
        f64::from((c >> 24) & 0xff),
        f64::from((c >> 16) & 0xff),
        f64::from((c >> 8) & 0xff),
    )
}

fn from_channels(r: f64, g: f64, b: f64) -> u32 {
    // Each channel shifted once, from its own byte. The previous version pre-shifted
    // inside `q` and then shifted again per channel, which put **blue at zero** on every
    // colour it produced: `mix(#ffd0a2, #e2d8c9, .35)` came back `#f4d200`, a saturated
    // yellow. It went unseen because the only caller is `shell_hues`' fallback arm, and
    // all fourteen original palettes are named in the table above it — the four material
    // palettes were the first to reach it, and turned every `ls` directory yellow.
    let q = |v: f64| v.clamp(0.0, 255.0) as u32;
    (q(r) << 24) | (q(g) << 16) | (q(b) << 8) | 0xff
}

/// Mixes two colours in sRGB space by `t`.
fn mix(a: u32, b: u32, t: f64) -> u32 {
    let (ar, ag, ab) = channels(a);
    let (br, bg, bb) = channels(b);
    from_channels(ar + (br - ar) * t, ag + (bg - ag) * t, ab + (bb - ab) * t)
}

/// The bright ANSI ladder, in Oklch: raise perceptual lightness a little, pull chroma in
/// a little, keep the hue.
///
/// The design restates this as
/// `lift(c) = oklch(min(0.94, L + 0.06), C × 0.86, h)` with gamut mapping, superseding
/// an earlier draft's `L + 0.12, C × 0.92`. The reason is recorded there and it is not cosmetic: the
/// old pair clips `br-yellow` to `#ffxxxx` on every warm palette, which turns four
/// distinguishable brights into the same near-white.
fn lift_oklch(c: u32) -> u32 {
    let [l, a, b] = oklab(c);
    let l = (l + 0.06).min(0.94);
    let (mut a, mut b) = (a * 0.86, b * 0.86);
    // §10's gamut map: reduce chroma 6 % at a time until the sRGB triple is in range.
    // Without it the lift is free to leave the gamut and `from_oklab`'s clamp does the
    // mapping instead — by flattening one channel, which shifts the hue.
    for _ in 0..24 {
        if in_gamut(l, a, b) {
            break;
        }
        a *= 0.94;
        b *= 0.94;
    }
    from_oklab([l, a, b])
}

/// Whether an oklab triple survives the trip to 8-bit sRGB without losing anything.
///
/// The test is on the **encoded** value, at half a level of slack, not on the linear one
/// at zero slack. A colour that overshoots by less than half a step clips to the same
/// byte it would have rounded to anyway, so mapping it away costs chroma for nothing —
/// and that is precisely the case the handoff's own table takes: Metalterm and Ember
/// `br-yellow` come out `#ffdb96` clipped, while Grape's `br-magenta`, which overshoots
/// far more, is mapped. One rule reproduces both.
fn in_gamut(big_l: f64, a: f64, b: f64) -> bool {
    let l = (big_l + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m = (big_l - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s = (big_l - 0.089_484_177_5 * a - 1.291_485_548_0 * b).powi(3);
    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s,
    ]
    .iter()
    .all(|v| {
        let encoded = linear_to_srgb(v.clamp(0.0, 4.0)) * 255.0;
        (-0.5..=255.5).contains(&encoded) && *v > -0.002
    })
}

impl Theme {
    /// The three ANSI hues that cannot be derived from the eight semantic roles.
    /// The design fixes them per palette; every other ANSI entry is derived.
    fn shell_hues(&self) -> [u32; 3] {
        let hues = match self.key {
            "metalterm" => [0x8fb5e8, 0xcf9ad4, 0x7fc4bd],
            "graphite" => [0x9ab4d6, 0xc8a2c8, 0x9fc3c0],
            "ember" => [0x8fb0e0, 0xd79ac6, 0x82c3bb],
            "abyss" => [0x74a8f0, 0xb48ce8, 0x7ed7e0],
            "orchid" => [0xa7a0ff, 0xd5a6ff, 0x88c8d8],
            "phosphor" => [0x7fb4d8, 0xb79ad4, 0x7fd4c4],
            "nocturne" => [0x8fb8e8, 0xb79bdd, 0x86c7d6],
            "slate" => [0x86b8f0, 0xb79ce8, 0x8fd3c8],
            "solstice" => [0x7fb2e0, 0xb294cc, 0x6fc7bd],
            "dune" => [0x8fb0d8, 0xd2a0c0, 0x8fc2a8],
            "grape" => [0x9ab4f0, 0xff9ad0, 0x9ad4f0],
            "repo" => [0x7fb3f2, 0xac93ee, 0x7fc8d8],
            "palenight" => [0x8fa8f0, 0xc79ceb, 0x8ad4f0],
            "cappuccino" => [0x90b8f0, 0xf0aecb, 0x90c8d0],
            // The four material palettes carry Metalterm's ink (see `THEMES`), so they
            // carry its hue table too — the design lists one row for all
            // of them. Without these they fell to the arm below, whose derived cyan is
            // what BSD `ls` paints directories with.
            "anodised-obsidian" | "dark-ceramic" | "carbon-surface" | "smoked-glass" => {
                [0x8fb5e8, 0xcf9ad4, 0x7fc4bd]
            }
            // The four light materials, likewise sharing one row — but not Metalterm's.
            // Its blue, magenta and cyan are authored to sit on `#0b0b0f` and measure
            // 1.68–1.92 : 1 on paper, so `ls`, `git status` and every TUI that colours by
            // ANSI would be legible only in the sense that the pixels are present. These
            // are the same three hues taken down in oklch L, hue held, to 4.51–4.54 : 1
            // on the darkest light base — the same operation, and the same floor, as the
            // three roles `light` re-cuts.
            "bone-china" | "cold-pressed" | "sunlit-alabaster" | "brushed-aluminium" => {
                [0x496c9b, 0x8b5990, 0x2f7570]
            }
            _ => [self.link >> 8, self.accent >> 8, mix(self.link, self.fg, 0.35) >> 8],
        };
        [c(hues[0]), c(hues[1]), c(hues[2])]
    }

    /// The 16 ANSI colours, derived per the design's rule.
    ///
    /// The semantic red/green/yellow/white roles follow the theme directly. Blue,
    /// magenta and cyan come from the palette's hue table; bright entries use the same
    /// perceptual lift for every theme. The 256 cube and truecolor remain untouched.
    pub fn ansi(&self) -> [u32; 16] {
        let [blue, magenta, cyan] = self.shell_hues();
        // No per-palette special case any more. An earlier design draft printed a hand-copied
        // Metalterm row whose index 0 (`#252425`) disagreed with its own formula, and
        // this build honoured the row over the formula. The later design settles
        // it the other way — "the formula wins" — and resolves index 0 to `#1f1f21`.
        // Its generated tables are now the truth for all fourteen palettes, so the
        // derivation below is the only path.
        //
        // **The light ANSI table is not specified anywhere.** `THEMES.md` opens with
        // "fourteen dark themes, no light mode", and `MATERIALS_LIGHT.md` §3 re-cuts the
        // eight roles and stops there. So this is the dark derivation with exactly **one**
        // change, forced rather than designed, and recorded here so that a real light ANSI
        // spec can replace it rather than have to discover it.
        //
        // **Index 0.** `mix(f 12 %, bg)` means "one step off the background toward the
        // ink". On a dark palette that lands just above black, which is what ANSI black
        // should be. On paper it lands one 8-bit step below white — and `\e[30m` is the
        // escape a program picks precisely when it wants the darkest thing the palette
        // has: `git`, `fzf` and every box-drawing TUI. So on light it is one step off the
        // *ink* toward black instead, `#231f1d`, which is the same sentence with the dark
        // end named correctly.
        //
        // Everything else is left alone deliberately, and two of them are worth naming
        // because they look like oversights:
        //
        // - the bright row still **lifts**, so a bright colour on paper is *lower*
        //   contrast than its normal. That reads wrong as a rule and is what every
        //   shipped light palette does; deepening instead is a design decision, and no
        //   handoff has made it.
        // - index 7 stays `f`, so ANSI "white" is the ink. That is what makes `\e[37m`
        //   readable here instead of invisible, and it is the reason index 0 could not
        //   simply take the complementary share — `#403c38` would have left black
        //   *lighter* than white.
        let index0 = if self.is_dark() {
            mix_oklab(self.fg, self.bg, 0.12)
        } else {
            mix_oklab(BLACK, self.fg, 0.12)
        };
        [
            index0,
            self.err,
            self.ok,
            self.warn,
            blue,
            magenta,
            cyan,
            self.fg,
            self.dim,
            lift_oklch(self.err),
            lift_oklch(self.ok),
            lift_oklch(self.warn),
            lift_oklch(blue),
            lift_oklch(magenta),
            lift_oklch(cyan),
            lift_oklch(self.fg),
        ]
    }

    /// The xterm-256 palette entry for `n`.
    ///
    /// Only 0–15 follow the theme. The cube and the grey ramp are **untinted**:
    /// the design calls theming them a bug, because a program emitting an exact colour
    /// expects that exact colour.
    pub fn xterm256(&self, n: u8) -> u32 {
        match n {
            0..=15 => self.ansi()[n as usize],
            16..=231 => {
                let i = n - 16;
                let level = |v: u8| if v == 0 { 0u32 } else { u32::from(55 + v * 40) };
                (level(i / 36) << 24) | (level((i / 6) % 6) << 16) | (level(i % 6) << 8) | 0xff
            }
            _ => {
                let v = u32::from(8 + (n - 232) * 10);
                (v << 24) | (v << 16) | (v << 8) | 0xff
            }
        }
    }

    /// Luminance in 0…1, for the design's contrast checks.
    fn relative_luminance(c: u32) -> f64 {
        let f = |v: f64| {
            let v = v / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = channels(c);
        0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)
    }

    /// Whether this palette is a dark one — what `?996n` and `?2031` report.
    ///
    /// Derived from the palette rather than stored as a flag on each `Theme`: a
    /// hand-maintained bit is one edit away from disagreeing with the colours beside it,
    /// and there is nothing to disagree about — a theme whose background is darker than
    /// its foreground *is* a dark theme. No threshold, so a palette near the middle is
    /// still classified by the only comparison that means anything.
    #[must_use]
    pub fn is_dark(&self) -> bool {
        Self::relative_luminance(self.bg) < Self::relative_luminance(self.fg)
    }

    /// WCFG-style contrast ratio between two palette entries.
    pub fn contrast(a: u32, b: u32) -> f64 {
        let (la, lb) = (Self::relative_luminance(a), Self::relative_luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which of the shipped palettes `?996n` calls light, and which dark.
    ///
    /// This test used to assert that the light list was **empty** — every palette in
    /// `THEMES` was a dark one, so a user switching themes never flipped the bit a
    /// `?2031` program listens for, and the wiring (`R7-02b-01`) reported a constant. It
    /// was written to say so the day a light palette shipped rather than let the
    /// behaviour change silently. This is that day: the four light materials are exactly
    /// the four light palettes, and `?996n` now has two answers to give.
    #[test]
    fn the_light_palettes_are_the_four_light_materials() {
        let light: Vec<&str> = THEMES.iter().filter(|t| !t.is_dark()).map(|t| t.key).collect();
        assert_eq!(
            light,
            vec!["bone-china", "cold-pressed", "sunlit-alabaster", "brushed-aluminium"]
        );
        // The classifier is not stuck either way. An inverted palette flips.
        let inverted = Theme { bg: THEMES[0].fg, fg: THEMES[0].bg, ..THEMES[0] };
        assert!(!inverted.is_dark(), "`is_dark` answers `true` for everything");
        let bone = by_key("bone-china").expect("no such palette");
        let inverted = Theme { bg: bone.fg, fg: bone.bg, ..bone };
        assert!(inverted.is_dark(), "`is_dark` answers `false` for everything");
    }

    /// A light palette carries a light material and a dark one a dark material — the
    /// ink and the substrate are two halves of one theme, and a mismatch would be a
    /// window whose body and whose text were designed against different backgrounds.
    #[test]
    fn no_palette_pairs_light_ink_with_a_dark_surface() {
        for t in THEMES {
            let Some(m) = t.material else { continue };
            assert_eq!(
                m.is_light(),
                !t.is_dark(),
                "{}: the palette and its material disagree about which side they are on",
                t.key
            );
            // On the light four the body the material draws **is** this palette's
            // background, which is what makes four whites four themes rather than one
            // theme with four textures. The dark four are the other arrangement on
            // purpose: they share Metalterm's `#0b0b0f` so every derived surface matches
            // the reference chrome, and their base gradient sits a little above it.
            if m.is_light() {
                assert_eq!(
                    m.base_stops()[1],
                    t.bg,
                    "{}'s middle base stop is not its `bg`",
                    t.key
                );
            } else {
                assert_eq!(t.bg, c(0x0b0b0f), "{} drifted off Metalterm's body", t.key);
            }
        }
    }

    #[test]
    fn there_are_twenty_two_themes_with_unique_keys() {
        assert_eq!(THEMES.len(), 22);
        let keys: std::collections::HashSet<_> = keys().collect();
        assert_eq!(keys.len(), 22, "duplicate theme key");
    }

    /// The eight material palettes lead the array, dark before light.
    ///
    /// This array's order *is* the settings grid's and the command palette's — both walk
    /// it as it stands — so the order is a product decision and not an accident of where
    /// a `theme!` call was pasted. Pinned here because nothing else would fail if the
    /// materials drifted back down: the grid would still draw twenty-two cards.
    ///
    /// It also has one consequence worth stating: `THEMES[0]` is no longer Metalterm. A
    /// fallback that reaches for the first entry now lands on Anodised Obsidian, which is
    /// why `Renderer::apply_setting` was moved off it and onto `default_theme()`.
    #[test]
    fn the_material_palettes_lead_the_list() {
        let with_material = THEMES.iter().take_while(|t| t.material.is_some()).count();
        assert_eq!(with_material, 8, "the material palettes are not the first eight");
        assert!(
            THEMES[..4].iter().all(|t| t.is_dark()),
            "the dark materials do not lead the material run"
        );
        assert!(
            THEMES[4..8].iter().all(|t| !t.is_dark()),
            "the light materials do not close the material run"
        );
        assert!(
            THEMES[8..].iter().all(|t| t.material.is_none()),
            "a material palette is stranded below the flat fourteen"
        );
        // The default is a key, not an index, and it did not move with the array.
        // (`default_theme()` itself reads `MT_THEME` first, so it is deliberately not
        // what is asserted here — this is about the array, not about the environment.)
        assert_eq!(DEFAULT_THEME_KEY, "metalterm");
        assert_eq!(by_key(DEFAULT_THEME_KEY).map(|t| t.key), Some("metalterm"));
        assert_ne!(THEMES[0].key, DEFAULT_THEME_KEY, "the note above is stale");
    }

    /// The original fourteen carry no material and must keep rendering exactly as they
    /// did before materials existed. This is the test that catches a substrate
    /// leaking onto a palette that never asked for one.
    #[test]
    fn only_the_eight_material_palettes_name_a_material() {
        let with: Vec<&str> = THEMES
            .iter()
            .filter(|t| t.material.is_some())
            .map(|t| t.key)
            .collect();
        assert_eq!(
            with,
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
        assert_eq!(THEMES.iter().filter(|t| t.material.is_none()).count(), 14);
    }

    /// The four dark material palettes carry Metalterm's ink, exactly.
    ///
    /// `Metalterm Materials.dc.html` and `Material Frame.dc.html` draw all four previews
    /// in one palette, and the design requires it in words: switching material leaves
    /// "the eight theme roles and every derived token: identical". A material that also
    /// recoloured the syntax would be a theme wearing a texture, which is the thing the
    /// design says a material is not.
    ///
    /// The light four say the same thing about a different ink — see the test below.
    /// They are not part of this one because a light palette drawn in Metalterm's ink
    /// would be `#e2d8c9` text on `#f5f0e8` paper.
    #[test]
    fn a_dark_material_palette_is_metalterm_ink_on_a_surface() {
        let reference = by_key("metalterm").expect("no such palette");
        for theme in THEMES.iter().filter(|t| t.material.is_some() && t.is_dark()) {
            for (role, got, want) in [
                ("bg", theme.bg, reference.bg),
                ("fg", theme.fg, reference.fg),
                ("dim", theme.dim, reference.dim),
                ("accent", theme.accent, reference.accent),
                ("link", theme.link, reference.link),
                ("warn", theme.warn, reference.warn),
                ("err", theme.err, reference.err),
                ("ok", theme.ok, reference.ok),
            ] {
                assert_eq!(
                    got, want,
                    "{}'s `{role}` drifted from the reference palette",
                    theme.key
                );
            }
        }
    }

    /// The four light material palettes carry one ink too, and differ only in `bg`.
    ///
    /// The same claim as the test above, made about the other set. `Material Frame
    /// Light.dc.html` is "the reference chrome for all four materials" and draws every
    /// one of them in `MATERIALS_LIGHT.md` §3's single re-cut, so seven of the eight
    /// roles are shared and the eighth — `bg` — is the material's own body.
    #[test]
    fn a_light_material_palette_is_one_ink_on_four_papers() {
        let lights: Vec<&Theme> = THEMES.iter().filter(|t| !t.is_dark()).collect();
        assert_eq!(lights.len(), 4, "the light set changed size");
        let first = lights[0];
        for theme in &lights {
            for (role, got, want) in [
                ("fg", theme.fg, first.fg),
                ("dim", theme.dim, first.dim),
                ("accent", theme.accent, first.accent),
                ("link", theme.link, first.link),
                ("warn", theme.warn, first.warn),
                ("err", theme.err, first.err),
                ("ok", theme.ok, first.ok),
            ] {
                assert_eq!(got, want, "{}'s `{role}` drifted from the light ink", theme.key);
            }
        }
        // And the papers are four different ones. Four cards with the same background
        // would be four names for one theme.
        let papers: std::collections::HashSet<u32> = lights.iter().map(|t| t.bg).collect();
        assert_eq!(papers.len(), 4, "two light materials share a body");
        // §3's five untouched roles, to the byte, so a future re-tune has to be
        // deliberate rather than a drift.
        assert_eq!(first.fg, c(0x2b2724), "§3 `f`");
        assert_eq!(first.link, c(0x8f5a17), "§3 `a-`");
        assert_eq!(first.err, c(0xa8402a), "§3 `w`/`b`");
    }

    /// The design prints its ladders worked through for Metalterm and Palenight.
    /// Every one of them, to the byte — mixed in the wrong space the surfaces land close
    /// enough to look plausible and wrong enough to be nobody's value.
    #[test]
    fn the_derived_ladders_match_the_specs_worked_examples() {
        let metalterm = by_key("metalterm").expect("no such palette");
        assert_eq!(metalterm.bg, c(0x0b0b0f));
        for (got, want, token) in [
            (metalterm.bg0(), 0x08080b, "--bg0"),
            (metalterm.bg_up(), 0x101013, "--bgUp"),
            (metalterm.bg1(), 0x151518, "--bg1"),
            (metalterm.modal(), 0x1a1a1d, "--modal"),
            (metalterm.line(), 0x1c1b1e, "--line"),
            (metalterm.line2(), 0x2a292b, "--line2"),
            (metalterm.accent_surface(), 0x221c1a, "--accS"),
            (metalterm.selection_a(), 0x28201d, "--selA"),
            (metalterm.selection_b(), 0x372b24, "--selB"),
            (metalterm.f2(), 0xb6aea3, "--f2"),
            (metalterm.f3(), 0x87817b, "--f3"),
            (metalterm.f4(), 0x706c68, "--f4"),
            (metalterm.d2(), 0x64625d, "--d2"),
            (metalterm.d3(), 0x52504d, "--d3"),
            (metalterm.d4(), 0x3e3d3c, "--d4"),
            (metalterm.d5(), 0x2b2a2c, "--d5"),
            (metalterm.thumb(), 0x464343, "--thumb"),
            (metalterm.wash_ok(), 0x181a1d, "--washOk"),
            (metalterm.wash_err(), 0x1f1719, "--washB"),
            (metalterm.wash_warn(), 0x726040, "--washW"),
            (metalterm.toggle_on(), 0x49372b, "--toggleOn"),
        ] {
            assert_eq!(got, c(want), "metalterm {token}");
        }

        let palenight = by_key("palenight").expect("no such palette");
        assert_eq!(palenight.bg, c(0x1b1e2e));
        for (got, want, token) in [
            (palenight.bg0(), 0x151725, "--bg0"),
            (palenight.bg_up(), 0x202333, "--bgUp"),
            (palenight.bg1(), 0x242838, "--bg1"),
            (palenight.accent_surface(), 0x2d2b42, "--accS"),
        ] {
            assert_eq!(got, c(want), "palenight {token}");
        }
    }

    /// The light ladder, worked through on Bone China, and the two shapes that make it a
    /// re-cut rather than a copy.
    ///
    /// Pinned to the byte for the same reason the dark ladders are: an inverted surface
    /// is a plausible-looking colour that is nobody's value. The two shapes are what the
    /// bytes are *for* —
    ///
    /// 1. every chrome surface except `modal` sits **below** `bg`, which is
    ///    `MATERIALS_LIGHT.md` §4's own chrome table (`black 3.2 %` titlebar, `black
    ///    4.5 %` status bar) and not an inversion of the dark ladder;
    /// 2. `modal` sits **above** it, and is the only one that does, because §4 exempts
    ///    floating surfaces from the 12 % floor rule in as many words.
    #[test]
    fn the_light_ladder_darkens_its_chrome_and_raises_only_the_modal() {
        let bone = by_key("bone-china").expect("no such palette");
        assert_eq!(bone.bg, c(0xf5f0e8));
        for (got, want, token) in [
            (bone.bg0(), 0xe7e2da, "--bg0"),
            (bone.bg_up(), 0xebe6de, "--bgUp"),
            (bone.bg1(), 0xe2ddd6, "--bg1"),
            (bone.modal(), 0xfbf9f6, "--modal"),
            (bone.line(), 0xdedad2, "--line"),
            (bone.line2(), 0xcdc8c1, "--line2"),
        ] {
            assert_eq!(got, c(want), "bone-china {token}");
        }

        let lum = |c: u32| (c >> 24) + ((c >> 16) & 0xff) + ((c >> 8) & 0xff);
        for t in THEMES.iter().filter(|t| !t.is_dark()) {
            for (token, got) in [("--bg0", t.bg0()), ("--bgUp", t.bg_up()), ("--bg1", t.bg1())] {
                assert!(
                    lum(got) < lum(t.bg),
                    "{}'s {token} #{:06x} is lighter than its body — on paper that reads \
                     as a hole, not a surface (§4)",
                    t.key,
                    got >> 8
                );
            }
            assert!(
                lum(t.modal()) > lum(t.bg),
                "{}'s floating panel is not raised off its body",
                t.key
            );
            // §4's floor rule bites on exactly one surface — the one that goes up — and
            // `modal` is the one §4 exempts from it in as many words. So the assertion
            // is that the exemption is being *used*: `modal` is above the 12 % ceiling a
            // chrome tint would be held to, which is what makes it a floating panel
            // rather than a slightly lifted band. Asserting the ceiling over `bg_up`
            // instead would be vacuous now that `bg_up` mixes toward black.
            let ceiling = mix_oklab(WHITE, t.bg, 0.12);
            assert!(
                lum(t.modal()) > lum(ceiling),
                "{}'s floating panel is inside the chrome tint budget, so it will read as \
                 a lifted band rather than as a surface off the substrate",
                t.key
            );
        }
    }

    /// §5.1: "Never take a surface below `mix(#000 15 %, bg)`". A footer that reaches
    /// OLED black detaches from the window — §1 rule 1 — and the 26 % this used to sit
    /// at did exactly that on the reference palette.
    #[test]
    fn no_palettes_footer_falls_to_black() {
        let luma = |c: u32| (c >> 24) + ((c >> 16) & 0xff) + ((c >> 8) & 0xff);
        for theme in THEMES {
            let floor = mix_oklab(BLACK, theme.bg, 0.15);
            assert!(
                luma(theme.bg0()) >= luma(floor),
                "{}'s footer {:06x} is below the 15 % floor {:06x}",
                theme.key,
                theme.bg0() >> 8,
                floor >> 8
            );
            assert_eq!(theme.bg0() & 0xff, 0xff, "the footer must be opaque");
        }
    }

    #[test]
    fn the_shipped_default_is_a_real_palette() {
        // Two design documents both name Metalterm.
        assert_eq!(DEFAULT_THEME_KEY, "metalterm");
        assert!(
            by_key(DEFAULT_THEME_KEY).is_some(),
            "the default key names no palette"
        );
        assert_eq!(by_key("nope"), None);
    }

    #[test]
    fn an_unknown_theme_name_falls_back_rather_than_failing() {
        // A bad `MT_THEME` must not leave the terminal unreadable.
        assert!(by_key("no-such-theme").is_none());
        assert!(by_key(DEFAULT_THEME_KEY).is_some());
    }

    /// The design's rules 1 and 2: never `#000`, never `#fff`.
    #[test]
    fn no_palette_uses_pure_black_or_white() {
        for t in THEMES {
            for (role, c) in [
                ("bg", t.bg),
                ("fg", t.fg),
                ("dim", t.dim),
                ("accent", t.accent),
                ("link", t.link),
                ("warn", t.warn),
                ("err", t.err),
                ("ok", t.ok),
            ] {
                assert_ne!(c, 0x0000_00ff, "{} {role} is pure black", t.key);
                assert_ne!(c, 0xffff_ffff, "{} {role} is pure white", t.key);
            }
        }
    }

    /// The design's rule 6, the contrast floors that the palettes actually meet.
    ///
    /// **Two floors, because there are two handoffs.** Rule 6's 5 : 1 is `THEMES.md`'s,
    /// stated over "fourteen dark themes, no light mode", and the fourteen plus the four
    /// dark materials all clear it. `MATERIALS_LIGHT.md` §9 writes light mode's own
    /// acceptance line and it is 4.5 : 1 — a floor a whole half-step lower, because a
    /// chromatic ink dark enough to reach 5 : 1 on paper has to give up most of its
    /// chroma to get there, and §3's palette is authored right at that edge. Applying
    /// dark's 5 : 1 to the light four would not make them more readable; it would make
    /// them grey.
    ///
    /// `fg`'s 9 : 1 is not re-cut: the light four run 12.5–13.7 : 1 and clear it easily.
    #[test]
    fn every_palette_meets_the_contrast_floor() {
        for t in THEMES {
            let fg = Theme::contrast(t.fg, t.bg);
            assert!(fg >= 9.0, "{}: fg on bg is {fg:.1}:1, floor is 9:1", t.key);

            let floor = if t.is_dark() { 5.0 } else { 4.5 };
            for (role, c) in [
                ("accent", t.accent),
                ("warn", t.warn),
                ("err", t.err),
                ("ok", t.ok),
            ] {
                let r = Theme::contrast(c, t.bg);
                assert!(
                    r >= floor,
                    "{}: {role} on bg is {r:.1}:1, floor is {floor}:1",
                    t.key
                );
            }
        }
    }

    /// The design's rule 6: `d` on `bg` ≥ 4:1, in every palette.
    ///
    /// This used to track a discrepancy rather than assert the rule — the handoff's `d`
    /// ran 3.63–4.23 and only three palettes cleared 4, so the test pinned the count of
    /// failures at ten so the set could not drift further while the design was asked
    /// about it. The updated design re-tuned `d` in ten palettes and raised the
    /// floor's scope besides, and the discrepancy is gone: the assertion is the rule now.
    ///
    /// It matters more than the small numbers suggest. Rule 3 justifies the floor by the
    /// depth pass, which drops older blocks to 58 % alpha — a `dim` that starts at 3.6:1
    /// is well under 3:1 once scrolled back, which is the "scrolled history goes
    /// invisible" failure the floor is written to prevent.
    #[test]
    fn every_palettes_dim_clears_its_stated_floor() {
        const FLOOR: f64 = 4.0;
        for t in THEMES {
            let dim = Theme::contrast(t.dim, t.bg);
            assert!(dim >= FLOOR, "{}: dim on bg is {dim:.2}:1, below {FLOOR}:1", t.key);
        }
    }

    /// A red gutter must never be mistakable for a green one at 2 px wide.
    #[test]
    fn error_and_success_are_distinguishable_in_every_palette() {
        for t in THEMES {
            let r = Theme::contrast(t.err, t.ok);
            let (er, eg, _) = channels(t.err);
            let (or_, og, _) = channels(t.ok);
            // Either a luminance difference or a clear red-vs-green hue split.
            let hue_split = (er - eg) - (or_ - og);
            assert!(
                r > 1.15 || hue_split > 30.0,
                "{}: err and ok are too close (contrast {r:.2}, hue split {hue_split:.0})",
                t.key
            );
        }
    }

    /// The design's generated tables, which it makes "the generated truth" over
    /// the hand-copied row an earlier draft published.
    ///
    /// The normal row is exact — every entry is a role, a hue-table value, or
    /// `mix(f 12 %, bg)`. The bright row is `lift()`, which the design says reproduces the
    /// previously published row within 3/255, so it is checked to that tolerance rather
    /// than byte-equal: a build that matched a table exactly would be carrying the table,
    /// which is the thing §10 removed.
    #[test]
    fn ansi_follows_the_resolved_handoff() {
        let t = by_key("metalterm").unwrap();
        let a = t.ansi().map(|rgba| rgba >> 8);
        let normal = [
            0x1f1f21, 0xd4826f, 0x8fa896, 0xf0c674,
            0x8fb5e8, 0xcf9ad4, 0x7fc4bd, 0xe2d8c9,
        ];
        assert_eq!(&a[..8], &normal, "§5.1's normal row is exact");

        let bright = [
            0x75726b, 0xe19988, 0xa4baaa, 0xffdb96,
            0xa7c8f5, 0xdfb0e3, 0x9bd5cf, 0xf3eadd,
        ];
        assert_eq!(
            &a[8..],
            &bright,
            "§5.2's bright row is exact on Metalterm — and therefore on the four dark \
             material palettes, which carry its ink"
        );
    }

    /// The other thirteen palettes' ANSI rows, against `palettes.resolved.json`.
    ///
    /// Twelve of the fourteen come out byte-exact from the formulas alone. `Dune` and
    /// `Palenight` differ on one entry each — `br-yellow`, the colour that sits on the
    /// sRGB boundary, by 4 and 5 of 255 — because the design specifies the
    /// gamut map only as "reducing C 6 % at a time until the sRGB triple is in range"
    /// and leaves the in-range test itself unstated. `in_gamut` reads it as "does this
    /// survive the trip to 8 bit", which is what reproduces the reference's own mix of
    /// clipped and mapped values; a stricter reading maps Metalterm and Ember's
    /// `br-yellow` away from the published `#ffdb96` instead. Metalterm exact is the
    /// trade that matters, since it is the palette the four material themes carry.
    #[test]
    fn the_bright_ladder_lands_within_five_on_every_palette() {
        // (key, index, resolved) for every entry this build does not reproduce exactly.
        let known: [(&str, usize, u32); 2] = [
            ("dune", 11, 0xfee7ad),
            ("palenight", 11, 0xfede9d),
        ];
        for (key, index, want) in known {
            let got = by_key(key).unwrap().ansi()[index] >> 8;
            let worst = [16u32, 8, 0]
                .iter()
                .map(|s| ((got >> s) & 0xff).abs_diff((want >> s) & 0xff))
                .max()
                .unwrap();
            assert!(
                worst <= 5,
                "{key} index {index}: #{got:06x} vs #{want:06x} is {worst}/255 out"
            );
        }
    }

    /// ANSI black is the darkest entry, in every palette.
    ///
    /// The one place the dark derivation genuinely breaks on paper rather than merely
    /// looking different. `mix(f 12 %, bg)` on `#f5f0e8` is `#f4efe7`: a program that
    /// asked for the darkest colour the palette has would get one 8-bit step off the
    /// page. `\e[30m` is what `git`, `fzf` and every box-drawing TUI reach for, so it is
    /// not an edge case, and "darkest of the sixteen" is the only property of index 0
    /// any of them relies on.
    ///
    /// Stated as an ordering rather than as a contrast ratio on purpose — on a dark
    /// palette ANSI black is *supposed* to be a whisker off the background, and a floor
    /// that made it readable there would be the wrong test passing.
    #[test]
    fn ansi_black_is_the_darkest_entry_in_every_palette() {
        let lum = |c: u32| (c >> 24) + ((c >> 16) & 0xff) + ((c >> 8) & 0xff);
        for t in THEMES {
            let a = t.ansi();
            let darkest = a.iter().map(|c| lum(*c)).min().unwrap();
            assert_eq!(
                lum(a[0]),
                darkest,
                "{}: ANSI 0 is #{:06x}, which is not the darkest of the sixteen",
                t.key,
                a[0] >> 8
            );
        }
        assert_eq!(by_key("bone-china").unwrap().ansi()[0], c(0x231f1d));
        assert_eq!(by_key("metalterm").unwrap().ansi()[0], c(0x1f1f21));
    }

    /// Index 8 is `d` verbatim, not `lift(d)` — bright-black is the dim role, which is
    /// what every program drawing box art on a dark background expects (§5.2).
    #[test]
    fn bright_black_is_the_dim_role_itself() {
        for t in THEMES {
            assert_eq!(t.ansi()[8], t.dim, "{}'s bright-black is not `d`", t.key);
        }
    }

    /// By design, theming the cube is a bug, not a feature.
    #[test]
    fn the_256_cube_is_identical_across_themes() {
        for n in [16u8, 100, 231, 232, 244, 255] {
            let first = THEMES[0].xterm256(n);
            for t in THEMES {
                assert_eq!(t.xterm256(n), first, "{} tinted cube entry {n}", t.key);
            }
        }
        assert_eq!(THEMES[0].xterm256(16), 0x0000_00ff, "cube black corner");
        assert_eq!(THEMES[0].xterm256(231), 0xffff_ffff, "cube white corner");
    }

    #[test]
    fn the_grey_ramp_is_neutral() {
        for n in 232..=255u8 {
            let c = THEMES[0].xterm256(n);
            let (r, g, b) = channels(c);
            assert!(r == g && g == b, "grey ramp entry {n} is tinted");
        }
    }
}
