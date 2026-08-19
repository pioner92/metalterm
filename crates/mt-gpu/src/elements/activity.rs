//! The braille spinner.
//!
//! **Continuous** — §7.1 bans frame-stepped glyph swapping outright, so the ring is a
//! function of the frame clock evaluated in the shader. A running spinner uploads
//! nothing.
//!
//! This was the `activity` catalogue element until 2026-08-19: three spinners, a
//! lifecycle vocabulary and a card to show them on. The catalogue is gone and only the
//! braille ring survived it, because [`crate::detect`] draws it over a program's own
//! spinner — the one place any of this was reachable without naming it by hand.

use crate::elements::kit::Kit;
use crate::shape::{ShapeInstance, shape_anim};

/// The braille lattice (§6): 8 dots in a 2×4 grid, pitch 6.5 pt, dot 3.4 pt.
const BRAILLE_PITCH_PT: f64 = 6.5;
const BRAILLE_DOT_PT: f64 = 3.4;

/// Eight dots in a 2×4 lattice, lit in ring order.
///
/// The ring order matters: the dots are laid out in a grid but travel round its
/// perimeter, which is what makes the braille spinner read as rotation rather than as a
/// blinking block.
///
/// Public because [`crate::detect`] draws it in place of a program's own braille
/// spinner: the phase is a shader term, so ours turns at a steady rate and costs nothing
/// per frame, where the program's only advances when it writes another character.
pub fn braille(kit: &mut Kit, cx: f64, cy: f64, color: u32) {
    const RING: [(usize, usize); 8] = [
        (0, 0),
        (1, 0),
        (1, 1),
        (1, 2),
        (1, 3),
        (0, 3),
        (0, 2),
        (0, 1),
    ];
    let m = kit.metrics();
    let pitch = BRAILLE_PITCH_PT * m.scale;
    let dot = BRAILLE_DOT_PT * m.scale;
    let origin_x = cx - pitch * 0.5;
    let origin_y = cy - pitch * 1.5;

    for (index, &(col, row)) in RING.iter().enumerate() {
        kit.push_shape(ShapeInstance {
            origin: [
                (origin_x + col as f64 * pitch - dot / 2.0) as f32,
                (origin_y + row as f64 * pitch - dot / 2.0) as f32,
            ],
            size: [dot as f32, dot as f32],
            radius: (dot / 2.0) as f32,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: shape_anim::braille(index as u8),
            square_corners: 0,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    /// §6: the braille spinner is eight dots in a 2×4 lattice, each on its own phase of
    /// the ring.
    ///
    /// Drawn directly rather than through the element that used to host it: the card, its
    /// label and the other two spinners went with the catalogue, and the ring did not.
    #[test]
    fn the_braille_spinner_is_eight_dots_on_eight_phases() {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            braille(&mut kit, 100.0, 100.0, 0xFFFF_FFFF);
        }

        let dots: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::BRAILLE)
            .collect();
        assert_eq!(dots.len(), 8);

        let mut phases: Vec<u32> = dots.iter().map(|s| shape_anim::param(s.anim)).collect();
        phases.sort_unstable();
        assert_eq!(
            phases,
            (0..8).collect::<Vec<_>>(),
            "two dots share a phase — the ring would stutter"
        );
        // A 2x4 lattice: two distinct x, four distinct y.
        let xs: std::collections::BTreeSet<_> =
            dots.iter().map(|s| s.origin[0].to_bits()).collect();
        let ys: std::collections::BTreeSet<_> =
            dots.iter().map(|s| s.origin[1].to_bits()).collect();
        assert_eq!(xs.len(), 2, "the lattice is not two columns wide");
        assert_eq!(ys.len(), 4, "the lattice is not four rows tall");
    }
}
