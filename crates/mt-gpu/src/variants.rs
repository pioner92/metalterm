//! The Motion section's named variants.
//!
//! Each row is a small enum rather than a bit in [`crate::grid::fx`]: the passes are
//! independent and compose, but a row's chips are mutually exclusive, and a bitmask
//! cannot say "exactly one of seven". The discriminants are the wire format — the
//! shader switches on them — so they must match `cell.metal`'s `NL_*`, `KP_*` and
//! `BF_*` constants.

/// Parses a chip id, falling back to the row's default when the file holds something
/// this build does not know. §7: an unknown value never becomes a different setting.
macro_rules! variant {
    ($name:ident, $default:ident, { $($chip:literal => $var:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($var),+
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default
            }
        }

        impl $name {
            #[must_use]
            pub fn parse(text: &str) -> Self {
                match text {
                    $($chip => Self::$var,)+
                    _ => Self::$default,
                }
            }

            /// The discriminant the shader switches on. Declaration order is the wire
            /// format, so a chip may be appended but never reordered.
            #[must_use]
            pub fn code(self) -> u32 {
                self as u32
            }
        }
    };
}

variant!(BlockFold, Height, {
    "off" => Off,
    "height" => Height,
    "stagger" => Stagger,
    "wipe" => Wipe,
    "converge" => Converge,
    "seam" => Seam,
    "drain" => Drain,
});

variant!(NewLine, Stagger, {
    "off" => Off,
    "slide" => Slide,
    "stagger" => Stagger,
    "snap" => Snap,
    "glow" => Glow,
    "focus" => Focus,
    "recede" => Recede,
});

variant!(Commit, Carry, {
    "off" => Off,
    "carry" => Carry,
    "arc" => Arc,
    "lean" => Lean,
    "ripple" => Ripple,
    "streak" => Streak,
    "quantize" => Quantize,
});

variant!(Keypress, Extrude, {
    "off" => Off,
    "fade" => Fade,
    "rise" => Rise,
    "pop" => Pop,
    "extrude" => Extrude,
    "heat" => Heat,
    // Not in the design's six Keypress chips, and not in the settings mockup's chip row —
    // `echo` is one of four `Keypress.dc.html` explorations the handoff left unshipped
    // (`drop`, `ink`, `squeeze`, `echo`), added here by explicit request. Appended, never
    // inserted: declaration order is the wire format the shader switches on.
    "echo" => Echo,
    "drop" => Drop,
    "ink" => Ink,
    "squeeze" => Squeeze,
});

variant!(StatusPath, Slide, {
    "off" => Off,
    "slide" => Slide,
});

impl StatusPath {
    #[must_use]
    pub const fn longest_seconds(self) -> f64 {
        match self {
            Self::Off => 0.0,
            Self::Slide => 0.320,
        }
    }
}

variant!(StatusCounters, Odometer, {
    "off" => Off,
    "odometer" => Odometer,
    "drop" => Drop,
});

impl StatusCounters {
    #[must_use]
    pub const fn longest_seconds(self) -> f64 {
        match self {
            Self::Off => 0.0,
            Self::Odometer => 0.380,
            Self::Drop => 0.360,
        }
    }
}

variant!(CursorMotion, Ease, {
    "snap" => Snap,
    "ease" => Ease,
    "spring" => Spring,
    "smear" => Smear,
    "squash" => Squash,
    "phosphor" => Phosphor,
    "arc" => Arc,
    // `Cursor Motion.dc.html`'s two unshipped explorations, added by request. §5 files
    // them as "closer to cursor *shape* than to motion", and suggests Typography beside
    // the DECSCUSR shapes — but that row is what a *program* sets with `CSI SP q`, and
    // both of these need a caret in flight to mean anything. They belong to the motion
    // that produces them, so they live here.
    "warp" => Warp,
    "beam" => Beam,
});

// `Auto` is resolved per deletion before it reaches
// the shader: a single Backspace uses Iris, key repeat within 170 ms uses Echo. It stays
// the enum's default and the fallback `for_one_glyph` returns, but the Erase row stopped
// offering it as a chip on 2026-08-19 — the row's first chip is `off` now, which is where
// the separate `Decay` toggle went.
//
// `Off` is last rather than first, unlike every other variant list here: declaration order
// is the wire format the shader switches on, and moving `Auto` off 0 would repoint every
// mode already in a settings file. Nothing hands its code to the shader, and the thing
// that guarantees that is `Renderer::decay_enabled`, which tests the *mode* and not only
// `fx::DECAY` — the flag alone is not enough, because the command palette can flip it
// behind the row's back.
variant!(Decay, Auto, {
    "auto" => Auto,
    "iris" => Iris,
    "undertow" => Undertow,
    "echo" => Echo,
    "bleed" => Bleed,
    "unravel" => Unravel,
    "recede" => Recede,
    "sublime" => Sublime,
    "reverse" => Reverse,
    "sweep" => Sweep,
    "drain" => Drain,
    "dissolve" => Dissolve,
    "shatter" => Shatter,
    "collapse" => Collapse,
    "gravity" => Gravity,
    "off" => Off,
});

impl Decay {
    /// Whether this mode removes **one glyph**, which is the only thing a user's
    /// Backspace ever removes, by design.
    ///
    /// The list splits in two and the halves are not stylistic alternatives: the
    /// character modes answer "the user deleted a character", the grid modes answer "the
    /// application deleted a row or a screen" — `CSI M`, `del`, `clear`. A grid mode
    /// applied to a single Backspace is a per-column front, stagger or noise threshold
    /// with `n = 1` to run across, so it degenerates into a light show on one cell, and
    /// `collapse`/`gravity` additionally want to take a row's *height* away, which §1.1
    /// forbids at character scale outright.
    ///
    /// The Erase row therefore offers these and only these. The six grid modes are still
    /// in the enum, in the shader and in `DecayPool`, but **nothing triggers them**: this
    /// build has no line-scale removal pass, so `CSI M`, `del` and `clear` do not spawn
    /// decay at all. They are parsed and kept so a settings file naming one survives a
    /// round trip, and they are ready for the pass the design describes — they are not
    /// reachable today.
    #[must_use]
    pub const fn is_character_scale(self) -> bool {
        matches!(
            self,
            Self::Auto
                | Self::Iris
                | Self::Undertow
                | Self::Echo
                | Self::Bleed
                | Self::Unravel
                | Self::Recede
                | Self::Sublime
                // §5: the one mode in both scales, and the only one with a particle pool.
                | Self::Shatter
        )
    }

    /// This mode if it can remove a single glyph, and the row's default if it cannot.
    ///
    /// A settings file written before the Erase row was narrowed can still name a grid
    /// mode, and so can one edited by hand (the settings file keeps unknown values rather
    /// than rejecting the file). Resolving here means the *input* path cannot run one
    /// whatever the file says.
    #[must_use]
    pub const fn for_one_glyph(self) -> Self {
        // `Off` removes nothing at either scale, so it is not "a mode that cannot do this
        // one" — resolving it to the default would turn the row's own off switch back on.
        if matches!(self, Self::Off) {
            return Self::Off;
        }
        if self.is_character_scale() {
            self
        } else {
            Self::Auto
        }
    }

    #[must_use]
    pub const fn duration_seconds(self) -> f32 {
        match self {
            Self::Auto => 0.230,
            Self::Iris => 0.230,
            Self::Undertow => 0.260,
            Self::Reverse => 0.240,
            Self::Bleed => 0.200,
            Self::Echo | Self::Sweep => 0.300,
            Self::Drain => 0.400,
            Self::Unravel | Self::Dissolve => 0.340,
            Self::Recede => 0.320,
            Self::Sublime => 0.420,
            Self::Shatter => 0.760,
            Self::Collapse => 0.420,
            Self::Gravity => 0.760,
            // Nothing is spawned, so nothing has a lifetime to keep the pacer awake for.
            Self::Off => 0.0,
        }
    }

    #[must_use]
    pub const fn pieces(self) -> usize {
        match self {
            Self::Iris => 2,
            Self::Echo => 4,
            Self::Unravel => 6,
            Self::Sublime => 11,
            Self::Shatter => 15,
            _ => 1,
        }
    }
}

#[cfg(test)]
mod decay_scale_tests {
    use super::Decay;

    /// By design the six grid-scale modes answer the *application* removing a row
    /// or a screen. Offering them for a Backspace put a per-column front, a noise
    /// threshold or a height collapse on one cell — "a light show on every Backspace",
    /// and in `collapse`'s and `gravity`'s case a row-layout change the character scale
    /// is not allowed to make at all.
    #[test]
    fn a_single_glyph_never_takes_a_grid_scale_mode() {
        for mode in [
            Decay::Reverse,
            Decay::Sweep,
            Decay::Drain,
            Decay::Dissolve,
            Decay::Collapse,
            Decay::Gravity,
        ] {
            assert!(!mode.is_character_scale(), "{mode:?} is a grid-scale mode");
            assert_eq!(
                mode.for_one_glyph(),
                Decay::Auto,
                "{mode:?} reached a one-glyph deletion"
            );
        }

        // §4's seven, and §5's `shatter` which is in both scales, are left alone.
        for mode in [
            Decay::Auto,
            Decay::Iris,
            Decay::Undertow,
            Decay::Echo,
            Decay::Bleed,
            Decay::Unravel,
            Decay::Recede,
            Decay::Sublime,
            Decay::Shatter,
        ] {
            assert!(
                mode.is_character_scale(),
                "{mode:?} is a character-scale mode"
            );
            assert_eq!(mode.for_one_glyph(), mode);
        }
    }

    /// And the Erase row offers exactly those, plus its own `off` — a chip the input path
    /// would silently refuse is worse than no chip.
    #[test]
    fn the_erase_row_lists_only_what_a_backspace_can_run() {
        let mut off_chips = 0;
        for (_, value) in mt_core::settings::choices(mt_core::Field::DecayMode) {
            let chip = value.as_text().expect("a chip that is not text");
            let mode = Decay::parse(chip);
            if mode == Decay::Off {
                // The row's switch, not a mode: it runs no burst at all, which is a thing
                // a Backspace can do and the one state the old `Decay` toggle used to hold.
                off_chips += 1;
                assert_eq!(
                    mode.for_one_glyph(),
                    Decay::Off,
                    "`off` resolved back into a mode, so the row cannot turn the effect off"
                );
                continue;
            }
            assert!(
                mode.is_character_scale(),
                "the Erase row offers {chip}, which no Backspace can run"
            );
        }
        assert_eq!(
            off_chips, 1,
            "the Erase row is the only place decay is switched off"
        );
    }
}

/// How one row behaves inside the fold's container envelope.
///
/// The container animates height in every variant; these are the *rows inside it*, which
/// is the only thing the seven chips actually differ on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FoldRow {
    /// When this row starts, in seconds at `s = 1`. §10 caps it at the container's own
    /// duration, which the renderer applies — an element delay may not outlive its
    /// container.
    pub delay: f64,
    /// How long the row itself runs, in seconds at `s = 1`.
    pub span: f64,
    /// Where the row travels from, in device pixels relative to its settled position.
    pub offset: [f32; 2],
    /// The row's alpha at the start of its own span.
    pub from_alpha: f32,
    /// §1 `Wipe`: reveal the row left→right instead of scaling the container.
    pub wipe: bool,
}

/// §1 `Height` sends each row further than the last. Left unbounded that is −1806 px on a
/// 300-row block, so the ramp is capped: past this the cascade reads the same and the
/// lowest rows no longer fly in from outside the window.
const FOLD_CASCADE_MAX: f32 = 96.0;

impl BlockFold {
    /// `i` is the row's index within the fold, `n` the number of rows taking part.
    #[must_use]
    pub fn row(self, i: usize, n: usize) -> FoldRow {
        let index = i as f64;
        // The default row treatment, which `Wipe` and `Seam` also use — they differ from
        // `Height` in the container and in the seam rule, not in the rows.
        let height = FoldRow {
            delay: index * 0.010,
            span: 0.240,
            offset: [0.0, -(((i + 1) as f32) * 6.0).min(FOLD_CASCADE_MAX)],
            from_alpha: 0.2,
            wipe: false,
        };
        match self {
            Self::Off => FoldRow {
                delay: 0.0,
                span: 0.0,
                offset: [0.0, 0.0],
                from_alpha: 1.0,
                wipe: false,
            },
            Self::Height | Self::Seam => height,
            Self::Wipe => FoldRow {
                wipe: true,
                ..height
            },
            // Reads as a deal of cards.
            Self::Stagger => FoldRow {
                delay: index * 0.018,
                span: 0.170,
                offset: [0.0, -4.0],
                from_alpha: 0.0,
                wipe: false,
            },
            // Rows arrive from alternating sides, so the fold resolves middle-outward.
            Self::Converge => {
                let middle = n.saturating_sub(1) as f64 / 2.0;
                FoldRow {
                    delay: (index - middle).abs() * 0.016,
                    span: 0.210,
                    offset: [if i.is_multiple_of(2) { 26.0 } else { -26.0 }, 0.0],
                    from_alpha: 0.0,
                    wipe: false,
                }
            }
            // The row order is inverted relative to `Stagger`, so the block empties from
            // the bottom like a column of liquid.
            Self::Drain => FoldRow {
                delay: (n.saturating_sub(1).saturating_sub(i)) as f64 * 0.020,
                span: 0.190,
                offset: [-18.0, 0.0],
                from_alpha: 0.0,
                wipe: false,
            },
        }
    }
}

impl NewLine {
    /// The longest this variant runs at `s = 1`, in seconds.
    ///
    /// §0.5 requires the animation to *stop*: the pacer stays awake for exactly this long
    /// and no longer, so an idle terminal puts the GPU back to sleep. These must match
    /// `cell.metal`'s `NL_*_DURATION` constants — `Stagger` adds §2's clamped total.
    #[must_use]
    pub fn longest_seconds(self) -> f64 {
        match self {
            Self::Off => 0.0,
            Self::Slide => 0.230,
            Self::Stagger => 0.130 + 0.400,
            Self::Snap => 0.150,
            Self::Glow => 0.540,
            Self::Focus => 0.290,
            // The dip on every other row outlives the new row's own fade.
            Self::Recede => 0.460,
        }
    }
}

impl Keypress {
    /// The longest this variant runs at `s = 1`, in seconds. Matches `cell.metal`'s
    /// `KP_*_DURATION`.
    #[must_use]
    pub fn longest_seconds(self) -> f64 {
        match self {
            Self::Off => 0.0,
            Self::Fade => 0.110,
            Self::Rise | Self::Pop | Self::Extrude => 0.150,
            Self::Heat => 0.460,
            // The ghost outlives the glyph's own arrival, so the pacer has to cover it.
            Self::Echo => 0.220,
            Self::Drop => 0.190,
            Self::Ink => 0.180,
            Self::Squeeze => 0.160,
        }
    }
}

/// §0.1's shared easings, as their literal control points.
///
/// Spelled out rather than approximated by a polynomial: `OUT` and `EASE` are close
/// enough to each other that a stand-in curve blurs the distinction the design draws
/// between an entrance and an exit, and `SNAP_FEED` overshoots, which no monotone
/// approximation reproduces at all.
pub const EASE: [f64; 4] = [0.22, 0.9, 0.24, 1.0];
pub const OUT: [f64; 4] = [0.4, 0.0, 0.2, 1.0];
/// §2 `Snap`: the line is instant, the scroll has weight.
pub const SNAP_FEED: [f64; 4] = [0.18, 1.5, 0.36, 1.0];

/// Evaluates a CSS `cubic-bezier(x1, y1, x2, y2)` at `t`.
///
/// The curve is parametric, so `y` is not a direct function of `t` — the parameter `u`
/// that puts `x(u) = t` has to be solved for first. Newton converges in a handful of
/// steps here because `x` is monotone for any legal control points, and the bisection
/// fallback covers the flat spots where the derivative vanishes.
#[must_use]
pub fn bezier(c: [f64; 4], t: f64) -> f64 {
    let (x1, y1, x2, y2) = (c[0], c[1], c[2], c[3]);
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 || t >= 1.0 {
        return t;
    }
    // B(u) for one axis, with p0 = 0 and p3 = 1 folded in.
    let axis = |p1: f64, p2: f64, u: f64| {
        let v = 1.0 - u;
        3.0 * v * v * u * p1 + 3.0 * v * u * u * p2 + u * u * u
    };
    let dx = |u: f64| {
        let v = 1.0 - u;
        3.0 * v * v * x1 + 6.0 * v * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2)
    };

    let mut u = t;
    for _ in 0..8 {
        let error = axis(x1, x2, u) - t;
        if error.abs() < 1e-7 {
            return axis(y1, y2, u);
        }
        let slope = dx(u);
        if slope.abs() < 1e-9 {
            break;
        }
        u -= error / slope;
    }
    // Newton stalled — bisect, which cannot.
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    let mut u = t;
    for _ in 0..24 {
        let x = axis(x1, x2, u);
        if (x - t).abs() < 1e-7 {
            break;
        }
        if x > t {
            hi = u;
        } else {
            lo = u;
        }
        u = (lo + hi) * 0.5;
    }
    axis(y1, y2, u)
}

/// §0.1: `s = duration / 260`, the multiplier every variant applies to its own numbers.
pub const BASE_DURATION_MS: f32 = 260.0;

/// §9: 0 ms is not a duration, it is every row set to `off` — so the scale bottoms out
/// at exactly zero and the shader's `age / (d * s)` saturates on the first frame.
#[must_use]
pub fn duration_scale(ms: i64) -> f32 {
    (ms.clamp(0, 600) as f32) / BASE_DURATION_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_chip_falls_back_to_the_rows_default() {
        assert_eq!(NewLine::parse("stagger"), NewLine::Stagger);
        assert_eq!(NewLine::parse("nonsense"), NewLine::Stagger);
        assert_eq!(Keypress::parse("pop"), Keypress::Pop);
        assert_eq!(Keypress::parse(""), Keypress::Extrude);
        // §5: this row has no `off`, so an unknown value must not invent one.
        assert_eq!(CursorMotion::parse("off"), CursorMotion::Ease);
        assert_eq!(CursorMotion::parse("snap"), CursorMotion::Snap);
    }

    /// §1: `Converge` resolves from the middle outward and arrives from alternating
    /// sides; `Drain` inverts `Stagger`'s row order so the block empties from the bottom.
    #[test]
    fn the_fold_variants_order_their_rows_as_the_spec_describes() {
        let n = 9;

        // Converge: the middle row starts first, the ends last, and the sides alternate.
        let middle = BlockFold::Converge.row(4, n);
        assert_eq!(middle.delay, 0.0, "the middle row did not start first");
        assert!(BlockFold::Converge.row(0, n).delay > middle.delay);
        assert_eq!(
            BlockFold::Converge.row(8, n).delay,
            BlockFold::Converge.row(0, n).delay
        );
        assert!(BlockFold::Converge.row(0, n).offset[0] > 0.0);
        assert!(BlockFold::Converge.row(1, n).offset[0] < 0.0);

        // Drain: the last row starts first, the first row last — inverted from Stagger.
        assert_eq!(BlockFold::Drain.row(n - 1, n).delay, 0.0);
        assert!(BlockFold::Drain.row(0, n).delay > BlockFold::Drain.row(n - 1, n).delay);
        assert_eq!(BlockFold::Stagger.row(0, n).delay, 0.0);
        assert!(BlockFold::Stagger.row(n - 1, n).delay > 0.0);

        // §1: `Off` is a real state — no delay, no travel, no fade.
        let off = BlockFold::Off.row(3, n);
        assert_eq!(
            (off.delay, off.span, off.offset, off.from_alpha),
            (0.0, 0.0, [0.0, 0.0], 1.0)
        );

        // Only `Wipe` clips.
        for variant in [
            BlockFold::Off,
            BlockFold::Height,
            BlockFold::Stagger,
            BlockFold::Converge,
            BlockFold::Seam,
            BlockFold::Drain,
        ] {
            assert!(!variant.row(0, n).wipe, "{variant:?} claimed a wipe");
        }
        assert!(BlockFold::Wipe.row(0, n).wipe);
    }

    /// §1 sends each `Height` row further than the last. Unbounded that is −1806 px on a
    /// 300-row block, which would fly the lowest rows in from outside the window.
    #[test]
    fn the_height_cascade_is_bounded() {
        for i in [0, 5, 50, 299] {
            let offset = BlockFold::Height.row(i, 300).offset[1];
            assert!(
                (-FOLD_CASCADE_MAX..=0.0).contains(&offset),
                "row {i} travels {offset} px"
            );
        }
        // It still ramps where it matters — the top rows are not all clamped together.
        assert!(BlockFold::Height.row(0, 300).offset[1] > BlockFold::Height.row(5, 300).offset[1]);
    }

    /// §0.1's easings are real cubic-beziers, so they must pin their endpoints exactly
    /// (§0.3 "it ends on the lattice") and `SNAP_FEED` must actually overshoot — that
    /// overshoot is the only thing distinguishing `Snap` from every other New line chip.
    #[test]
    fn the_shared_easings_behave_like_their_control_points() {
        for curve in [EASE, OUT, SNAP_FEED] {
            assert_eq!(bezier(curve, 0.0), 0.0);
            assert_eq!(bezier(curve, 1.0), 1.0);
            // Clamped, not extrapolated: a late frame must not fling anything.
            assert_eq!(bezier(curve, 2.0), 1.0);
            assert_eq!(bezier(curve, -1.0), 0.0);
        }

        // `EASE` is an ease-*out*: most of the distance is gone by the halfway point.
        assert!(bezier(EASE, 0.5) > 0.75, "EASE was {}", bezier(EASE, 0.5));
        // `OUT` is gentler at the start than `EASE`, which is what makes it read as an
        // exit rather than an entrance.
        assert!(bezier(OUT, 0.2) < bezier(EASE, 0.2));
        // And `SNAP_FEED` passes 1.0 before settling back onto it.
        let peak = (1..100)
            .map(|i| bezier(SNAP_FEED, f64::from(i) / 100.0))
            .fold(0.0_f64, f64::max);
        assert!(peak > 1.0, "SNAP_FEED never overshot; peak was {peak}");
    }

    /// §9: at 0 the scale is exactly 0, which is what makes it equal to all-`off`.
    #[test]
    fn duration_zero_is_off_and_the_default_is_unity() {
        assert_eq!(duration_scale(0), 0.0);
        assert_eq!(duration_scale(260), 1.0);
        assert_eq!(duration_scale(600), 600.0 / 260.0);
        assert_eq!(duration_scale(9_999), 600.0 / 260.0, "the slider's ceiling");
    }
}
