//! Transparent AppKit interaction washes over the window's existing Metal substrate.
//!
//! The renderer owns the complete background, including material grain and compositor
//! alpha. Painting another opaque `bg_up` / `bg1` here would hide both. Expressing each
//! tab colour as a minimal source-over wash preserves its opaque-theme appearance while
//! allowing the real substrate and desktop blur to remain visible beneath it.

use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct HeaderSurface {
    pub(super) opacity: f64,
}

impl HeaderSurface {
    pub(super) fn current() -> Self {
        let settings = mt_gpu::settings_store::shared();
        let settings = settings.borrow();
        let opacity = settings
            .get(mt_core::Field::WindowOpacity)
            .as_float()
            .unwrap_or(1.0);
        let transparent_bars = settings
            .get(mt_core::Field::TransparentBars)
            .as_bool()
            .unwrap_or(true);
        let reduce_transparency = opacity < 1.0
            && NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
        Self {
            opacity: surface_opacity(opacity, transparent_bars, reduce_transparency),
        }
    }

    pub(super) fn palette(self, theme: &Theme) -> Palette {
        let mut palette = Palette::for_theme(theme);
        palette.tab_rest = surface_wash(&palette.bg_up, &palette.tab_rest, self.opacity);
        palette.tab_hover = surface_wash(&palette.bg_up, &palette.tab_hover, self.opacity);
        palette.tab_selected = surface_wash(&palette.bg_up, &palette.tab_selected, self.opacity);
        palette.tab_selected_hover =
            surface_wash(&palette.bg_up, &palette.tab_selected_hover, self.opacity);
        palette.control_hover = surface_wash(&palette.bg_up, &palette.control_hover, self.opacity);
        palette.control_pressed =
            surface_wash(&palette.bg_up, &palette.control_pressed, self.opacity);
        palette
    }
}

/// Make the lifted tab a little easier to distinguish without adding a second view or
/// compositor effect. This colour is cached on palette changes, so dragging keeps the
/// existing allocation-free paint path.
pub(super) fn drag_ghost_fill(palette: &Palette) -> Retained<NSColor> {
    let alpha = palette.tab_selected.alphaComponent();
    palette
        .tab_selected
        .colorWithAlphaComponent(alpha + (1.0 - alpha) * 0.12)
}

fn surface_opacity(raw: f64, transparent_bars: bool, reduce_transparency: bool) -> f64 {
    if !transparent_bars || reduce_transparency || !raw.is_finite() {
        return 1.0;
    }
    let (min, max, _) = mt_core::settings::range(mt_core::Field::WindowOpacity);
    raw.clamp(min, max)
}

/// Smallest bounded source-over tint that recreates `target` on opaque `base`.
/// It also retains the maximum possible amount of a non-flat material beneath the tab.
fn tint_over(base: [f64; 3], target: [f64; 3]) -> [f64; 4] {
    let mut alpha: f64 = 0.0;
    for (base, target) in base.into_iter().zip(target) {
        let component_alpha = if target > base {
            (target - base) / (1.0 - base)
        } else if target < base {
            (base - target) / base
        } else {
            0.0
        };
        alpha = alpha.max(component_alpha);
    }
    if alpha <= f64::EPSILON {
        return [0.0; 4];
    }
    let channel =
        |index: usize| ((target[index] - base[index] * (1.0 - alpha)) / alpha).clamp(0.0, 1.0);
    [channel(0), channel(1), channel(2), alpha]
}

fn surface_wash(base: &NSColor, target: &NSColor, opacity: f64) -> Retained<NSColor> {
    let rgb = |colour: &NSColor| {
        [
            colour.redComponent(),
            colour.greenComponent(),
            colour.blueComponent(),
        ]
    };
    let [r, g, b, a] = tint_over(rgb(base), rgb(target));
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a * opacity)
}

/// Unlike `Palette::wash` (which sets an absolute alpha), structural motion must retain
/// the surface tint's intrinsic transparency while the tab fades in or out.
pub(super) fn faded_surface(colour: &NSColor, fraction: f64) -> Retained<NSColor> {
    colour.colorWithAlphaComponent(colour.alphaComponent() * fraction.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interaction_washes_reconstruct_the_existing_flat_colours() {
        let unpack = |packed: u32| {
            let [r, g, b, _] = packed.to_be_bytes();
            [r, g, b].map(|channel| f64::from(channel) / 255.0)
        };
        for theme in mt_core::theme::THEMES {
            let base = unpack(theme.bg_up());
            for packed in [
                theme.bg1(),
                theme.tab_rest(),
                theme.tab_hover(),
                theme.tab_selected(),
                theme.tab_selected_hover(),
            ] {
                let target = unpack(packed);
                let tint = tint_over(base, target);
                assert!(tint.iter().all(|value| (0.0..=1.0).contains(value)));
                assert!(tint[3] < 1.0, "{} became an opaque surface", theme.key);
                for index in 0..3 {
                    let composite = tint[index] * tint[3] + base[index] * (1.0 - tint[3]);
                    assert!((composite - target[index]).abs() < 1e-12, "{}", theme.key);
                }
            }
        }
    }

    #[test]
    fn opacity_preserves_the_explicit_bars_and_accessibility_policies() {
        assert_eq!(surface_opacity(0.6, true, false), 0.6);
        assert_eq!(surface_opacity(0.6, false, false), 1.0);
        assert_eq!(surface_opacity(0.6, true, true), 1.0);
        assert_eq!(surface_opacity(f64::NAN, true, false), 1.0);
        assert_eq!(surface_opacity(-1.0, true, false), 0.6);
        assert_eq!(surface_opacity(2.0, true, false), 1.0);
    }

    #[test]
    fn identical_and_extreme_colours_stay_finite() {
        assert_eq!(tint_over([0.0; 3], [0.0; 3]), [0.0; 4]);
        assert_eq!(tint_over([1.0; 3], [1.0; 3]), [0.0; 4]);
        assert_eq!(tint_over([0.0; 3], [1.0; 3]), [1.0; 4]);
        assert_eq!(tint_over([1.0; 3], [0.0; 3]), [0.0, 0.0, 0.0, 1.0]);
    }
}
