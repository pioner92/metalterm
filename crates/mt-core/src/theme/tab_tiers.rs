//! Tab surface tiers, stepped from the strip (`bg_up`) by a fixed OKLab lightness.
//!
//! A fixed share of `fg` gives a different visible step on every palette, so hover and
//! selection drifted apart between Metalterm and Palenight.

use super::{BLACK, Theme, mix_oklab, oklab};

/// (resting, hover, selected, selected + hover) as ΔL from the strip; paper needs smaller
/// steps. Resting is half of the old hover: the pill stays visible without competing.
const DARK: [f64; 4] = [0.0175, 0.045, 0.08, 0.092];
const LIGHT: [f64; 4] = [0.0125, 0.032, 0.05, 0.058];

impl Theme {
    #[must_use]
    pub fn tab_rest(&self) -> u32 {
        self.tab_step(0)
    }

    #[must_use]
    pub fn tab_hover(&self) -> u32 {
        self.tab_step(1)
    }

    #[must_use]
    pub fn tab_selected(&self) -> u32 {
        self.tab_step(2)
    }

    /// Only a nudge: hovering the current tab must not read as a third state.
    #[must_use]
    pub fn tab_selected_hover(&self) -> u32 {
        self.tab_step(3)
    }

    /// Toward `fg` on dark and toward black on light, as `bg1` does. OKLab mixing is
    /// linear in L, so the share for an exact ΔL is solved directly.
    fn tab_step(&self, tier: usize) -> u32 {
        let (toward, delta) = if self.is_dark() {
            (self.fg, DARK[tier])
        } else {
            (BLACK, LIGHT[tier])
        };
        let strip = self.bg_up();
        let span = (oklab(toward)[0] - oklab(strip)[0]).abs();
        let share = if span > f64::EPSILON {
            (delta / span).min(1.0)
        } else {
            0.0
        };
        mix_oklab(toward, strip, share as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_palette_gets_the_same_ordered_tab_steps() {
        for theme in crate::theme::THEMES {
            let strip = oklab(theme.bg_up())[0];
            let step = |colour: u32| (oklab(colour)[0] - strip).abs();
            let steps = [
                step(theme.tab_rest()),
                step(theme.tab_hover()),
                step(theme.tab_selected()),
                step(theme.tab_selected_hover()),
            ];
            let want = if theme.is_dark() { DARK } else { LIGHT };
            for (got, want) in steps.into_iter().zip(want) {
                assert!((got - want).abs() < 0.004, "{}: {got} vs {want}", theme.key);
            }
            assert!(steps.windows(2).all(|pair| pair[0] < pair[1]), "{}", theme.key);
        }
    }
}
