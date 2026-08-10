//! Palettes (THEMES.md).
//!
//! A theme is **eight semantic colours**. Nothing in the renderer or the chrome may
//! hardcode a colour outside this set — THEMES §1 is explicit that a theme name typed
//! into a string anywhere else is a bug.
//!
//! The ANSI table and the 256-colour cube are derived here too, per THEMES §6: the 16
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
}

impl Theme {
    /// §7's `--bg0`: the darker chrome surface the status bar is filled with.
    #[must_use]
    pub fn bg0(&self) -> u32 {
        let channel = |shift: u32| {
            let value = f32::from(((self.bg >> shift) & 0xff) as u8) * BG0_SHADE;
            (value.round() as u32).min(0xff) << shift
        };
        channel(24) | channel(16) | channel(8) | 0xff
    }
}

const fn c(rgb: u32) -> u32 {
    (rgb << 8) | 0xff
}

/// The window chrome's darker surface — `SESSION.md` §7's `--bg0`, the footer's fill —
/// as a share of the palette's own background.
///
/// One factor for all fourteen, by decision rather than by fit: Metalterm's authored
/// `#0b0b10 → #040406` is this ratio exactly, and every other palette takes the same
/// step down from its own base so a new theme needs nothing added here.
const BG0_SHADE: f32 = 0.37;

macro_rules! theme {
    ($key:literal, $name:literal, $note:literal,
     $bg:literal, $fg:literal, $dim:literal, $accent:literal,
     $link:literal, $warn:literal, $err:literal, $ok:literal) => {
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
        }
    };
}

/// The fourteen palettes, in the order THEMES.md lists them.
pub const THEMES: [Theme; 14] = [
    // §2 The product's own palette, and the reference for anything drawn after the first
    // handoff — the settings screen, the app icon, the agent status light. Near-neutral
    // background with the hue in the ink: colder walls, warmer text.
    theme!(
        "metalterm",
        "Metalterm",
        "soot, orange accent",
        0x0b0b10,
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
        0x75726b,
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
        0x836b5a,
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
        0x5a7488,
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
        0x74678e,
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
        0x4e7766,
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
        0x6d7a90,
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
        0x6b7585,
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
        0x77719a,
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
        0x6f7496,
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
        0x7a748f,
        0xf0aecb,
        0x90b8f0,
        0xf0d296,
        0xef8c9b,
        0x9fdcb4
    ),
];

/// The palette that ships selected.
///
/// **Metalterm**, which is what THEMES §2 and `SETTINGS.md` §8 both ask for: the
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
    let q = |v: f64| (v.clamp(0.0, 255.0) as u32) << 8;
    (q(r) << 16) | (q(g) << 8) | q(b) >> 8 | 0xff
}

/// Mixes two colours in sRGB space by `t`.
fn mix(a: u32, b: u32, t: f64) -> u32 {
    let (ar, ag, ab) = channels(a);
    let (br, bg, bb) = channels(b);
    from_channels(ar + (br - ar) * t, ag + (bg - ag) * t, ab + (bb - ab) * t)
}

/// Lightens toward white by `t`.
fn lift(c: u32, t: f64) -> u32 {
    mix(c, 0xffff_ffff, t)
}

impl Theme {
    /// The 16 ANSI colours, derived per THEMES §6.
    ///
    /// `red ≈ err`, `green ≈ ok`, `yellow ≈ warn`, `blue ≈ link`, `magenta ≈ accent`,
    /// `cyan ≈` a desaturated link, `white ≈ fg`, `black ≈` bg lifted ~12 %. Brights are
    /// the same hues, lifted.
    pub fn ansi(&self) -> [u32; 16] {
        let cyan = mix(self.link, self.fg, 0.35);
        [
            lift(self.bg, 0.12),
            self.err,
            self.ok,
            self.warn,
            self.link,
            self.accent,
            cyan,
            self.fg,
            self.dim,
            lift(self.err, 0.12),
            lift(self.ok, 0.12),
            lift(self.warn, 0.12),
            lift(self.link, 0.12),
            lift(self.accent, 0.12),
            lift(cyan, 0.12),
            lift(self.fg, 0.12),
        ]
    }

    /// The xterm-256 palette entry for `n`.
    ///
    /// Only 0–15 follow the theme. The cube and the grey ramp are **untinted**:
    /// THEMES §6 calls theming them a bug, because a program emitting an exact colour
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

    /// Luminance in 0…1, for the contrast checks in THEMES §1.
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

    #[test]
    fn there_are_fourteen_themes_with_unique_keys() {
        assert_eq!(THEMES.len(), 14);
        let keys: std::collections::HashSet<_> = keys().collect();
        assert_eq!(keys.len(), 14, "duplicate theme key");
    }

    /// Metalterm is the palette `--bg0` was authored against, and one shade for all
    /// fourteen has to reproduce it exactly.
    #[test]
    fn the_reference_palettes_chrome_shade_is_exact() {
        let theme = by_key("metalterm").expect("no such palette");
        assert_eq!(theme.bg, c(0x0b0b10));
        assert_eq!(theme.bg0(), c(0x040406));
    }

    /// A palette the design has not named a `--bg0` for still gets one, and it is darker
    /// than the background it came from rather than equal to it.
    #[test]
    fn an_unauthored_palette_still_has_a_chrome_shade() {
        let theme = by_key("graphite").expect("no such palette");
        let luma = |c: u32| (c >> 24) + ((c >> 16) & 0xff) + ((c >> 8) & 0xff);
        assert!(luma(theme.bg0()) < luma(theme.bg));
        assert_eq!(theme.bg0() & 0xff, 0xff, "the chrome shade must be opaque");
    }

    #[test]
    fn the_shipped_default_is_a_real_palette() {
        // THEMES §2 and `SETTINGS.md` §8 both name Metalterm.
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

    /// THEMES §1 rules 1 and 2: never `#000`, never `#fff`.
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

    /// THEMES §1 rule 6, the contrast floors that the palettes actually meet.
    #[test]
    fn every_palette_meets_the_contrast_floor() {
        for t in THEMES {
            let fg = Theme::contrast(t.fg, t.bg);
            assert!(fg >= 9.0, "{}: fg on bg is {fg:.1}:1, floor is 9:1", t.key);

            for (role, c) in [
                ("accent", t.accent),
                ("warn", t.warn),
                ("err", t.err),
                ("ok", t.ok),
            ] {
                let r = Theme::contrast(c, t.bg);
                assert!(
                    r >= 5.0,
                    "{}: {role} on bg is {r:.1}:1, floor is 5:1",
                    t.key
                );
            }
        }
    }

    /// `dim` is the one role that misses its own stated floor, and it does so in ten of
    /// the fourteen palettes.
    ///
    /// THEMES §1 rule 6 asks for `d` on `bg` ≥ 4:1. Measured, the set runs 3.63–4.23,
    /// with only Solstice, Dune and Repo clearing 4. The palette values here are the
    /// handoff's, unmodified — this is a discrepancy in the design, reported rather than
    /// silently corrected, because changing someone's palette to satisfy their own test
    /// is the wrong repair.
    ///
    /// It matters more than the small numbers suggest: rule 3 justifies the floor by the
    /// depth pass, which drops older blocks to 58 % alpha. A `dim` that starts at 3.6:1
    /// is well under 3:1 once scrolled back, which is exactly the "scrolled history goes
    /// invisible" failure rule 3 is written to prevent.
    ///
    /// The assertion holds the line at the *measured* worst case so the set cannot drift
    /// further while the discrepancy is open.
    #[test]
    fn dim_contrast_is_tracked_against_its_measured_floor() {
        const STATED_FLOOR: f64 = 4.0;
        const MEASURED_FLOOR: f64 = 3.6;

        let mut below = Vec::new();
        for t in THEMES {
            let dim = Theme::contrast(t.dim, t.bg);
            assert!(
                dim >= MEASURED_FLOOR,
                "{}: dim on bg is {dim:.2}:1, below even the measured floor of \
                 {MEASURED_FLOOR}:1 — this palette got worse, not just non-conforming",
                t.key
            );
            if dim < STATED_FLOOR {
                below.push((t.key, dim));
            }
        }

        // Pinned so that fixing the palettes shows up as a test failure to update,
        // rather than passing silently and leaving the note above stale.
        assert_eq!(
            below.len(),
            10,
            "the set of palettes missing the 4:1 dim floor changed: {below:?}"
        );
    }

    /// A red gutter must never be mistakable for a green one at 2 px wide (THEMES §7).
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

    #[test]
    fn ansi_follows_the_theme_for_the_first_sixteen() {
        let t = default_theme();
        let a = t.ansi();
        assert_eq!(a[1], t.err, "red should be the theme's error colour");
        assert_eq!(a[2], t.ok, "green should be the theme's success colour");
        assert_eq!(a[3], t.warn, "yellow should be the theme's warning colour");
        assert_eq!(a[4], t.link);
        assert_eq!(a[5], t.accent);
        assert_eq!(a[7], t.fg);
        assert_ne!(a[0], 0x0000_00ff, "ANSI black must be bg lifted, not #000");
    }

    /// THEMES §6: theming the cube is a bug, not a feature.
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
