//! `activity` — Activity (OUTPUT_ELEMENTS §6, PROGRESS).
//!
//! Three spinners, **all continuous** — §7.1 bans frame-stepped glyph swapping outright,
//! so every curve here is a function of the frame clock evaluated in the shader. A
//! running spinner uploads nothing.

use crate::elements::kit::{Align, Kit, Rect, Role, Truncate};
use crate::shape::{ShapeInstance, shape_anim};

/// The braille lattice (§6): 8 dots in a 2×4 grid, pitch 6.5 pt, dot 3.4 pt.
const BRAILLE_PITCH_PT: f64 = 6.5;
const BRAILLE_DOT_PT: f64 = 3.4;
/// The line spinner: a 15 pt round-capped stroke, 2.2 pt wide.
const LINE_LEN_PT: f64 = 15.0;
const LINE_WIDTH_PT: f64 = 2.2;
/// The orbiting dots: four on a 7.5 pt orbit.
const ORBIT_RADIUS_PT: f64 = 7.5;
const ORBIT_DOT_PT: f64 = 3.4;

/// The canonical state vocabulary (§6): "These four words are the canonical state
/// vocabulary; use them everywhere."
///
/// Exposed as a type rather than four strings so no element can invent a fifth word or
/// pair a state with the wrong role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    Queued,
    Running,
    Done,
    Failed,
}

impl Lifecycle {
    pub const ALL: [Self; 4] = [Self::Queued, Self::Running, Self::Done, Self::Failed];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub const fn role(self) -> Role {
        match self {
            Self::Queued => Role::Dim,
            Self::Running => Role::Accent,
            Self::Done => Role::Ok,
            Self::Failed => Role::Err,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Activity<'a> {
    pub label: &'a str,
    /// `"0:04.2"`, pre-formatted. This is the element's one legitimate per-second
    /// upload: the counter's glyphs change, so they are rewritten — everything else is
    /// a shader curve.
    pub elapsed: &'a str,
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Activity) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());

    // ---- label, elapsed counter right-aligned ----
    let line_y = rect.y + baseline;
    let elapsed_w = kit.body_width(model.elapsed);
    kit.body_truncated(
        model.label,
        [left, line_y],
        fg,
        right - elapsed_w - m.cell_w - left,
        Truncate::Tail,
    );
    kit.body(model.elapsed, [right - elapsed_w, line_y], dim);

    // ---- the three spinners, evenly spaced on one row ----
    let row_centre = rect.y + m.row_pitch * 2.0;
    let column = (right - left) / 3.0;
    braille(kit, left + column * 0.5, row_centre, accent);
    line(kit, left + column * 1.5, row_centre, accent);
    orbit(kit, left + column * 2.5, row_centre, accent);

    // ---- the lifecycle vocabulary ----
    let pill_y = rect.y + m.row_pitch * 3.5;
    let mut x = left;
    for state in Lifecycle::ALL {
        x += kit.pill(state.label(), x, pill_y, state.role(), 10.0, Align::Leading) + 8.0 * m.scale;
    }

    kit.caption(model.caption, rect);
}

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

/// A round-capped stroke turning once per 620 ms.
fn line(kit: &mut Kit, cx: f64, cy: f64, color: u32) {
    let m = kit.metrics();
    let len = LINE_LEN_PT * m.scale;
    let width = LINE_WIDTH_PT * m.scale;
    kit.push_shape(ShapeInstance {
        origin: [(cx - len / 2.0) as f32, (cy - width / 2.0) as f32],
        size: [len as f32, width as f32],
        // Radius half the width is a capsule: the round cap §6 asks for, for free.
        radius: (width / 2.0) as f32,
        stroke_w: 0.0,
        fill: color,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::SPIN,
        square_corners: 0,
    });
}

/// Four dots circling a 7.5 pt orbit, brightest at the head.
fn orbit(kit: &mut Kit, cx: f64, cy: f64, color: u32) {
    let m = kit.metrics();
    let radius = ORBIT_RADIUS_PT * m.scale;
    let dot = ORBIT_DOT_PT * m.scale;
    for index in 0..4u8 {
        kit.push_shape(ShapeInstance {
            origin: [(cx - dot / 2.0) as f32, (cy - dot / 2.0) as f32],
            size: [dot as f32, dot as f32],
            radius: (dot / 2.0) as f32,
            stroke_w: 0.0,
            fill: color,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: shape_anim::orbit(index, radius),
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

    fn draw_model() -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let model = Activity {
            label: "Building mt-gpu",
            elapsed: "0:04.2",
            caption: "no spinner advances by swapping glyph frames",
        };
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE },
                &model,
            );
        }
        (list, m, theme)
    }

    /// §7.1: "No frame-stepped glyph swapping anywhere." Every moving part of this
    /// element is geometry on a shader curve — if any of it were a glyph, the element
    /// would be re-uploading text every frame.
    #[test]
    fn every_moving_part_is_geometry_on_a_curve() {
        let (list, _, _) = draw_model();
        let animated = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) != shape_anim::NONE)
            .count();
        // 8 braille dots + 1 line + 4 orbit dots.
        assert_eq!(animated, 13, "a spinner part is not on a curve");
    }

    /// §6: the braille spinner is eight dots in a 2×4 lattice, each on its own phase of
    /// the ring.
    #[test]
    fn the_braille_spinner_is_eight_dots_on_eight_phases() {
        let (list, _, _) = draw_model();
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
        let xs: std::collections::BTreeSet<_> = dots.iter().map(|s| s.origin[0].to_bits()).collect();
        let ys: std::collections::BTreeSet<_> = dots.iter().map(|s| s.origin[1].to_bits()).collect();
        assert_eq!(xs.len(), 2, "the lattice is not two columns wide");
        assert_eq!(ys.len(), 4, "the lattice is not four rows tall");
    }

    /// §6: the line spinner is a **round-capped** stroke — which is a capsule, so the
    /// cap comes from the radius rather than from extra geometry.
    #[test]
    fn the_line_spinner_is_a_single_round_capped_capsule() {
        let (list, m, _) = draw_model();
        let spinners: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::SPIN)
            .collect();
        assert_eq!(spinners.len(), 1, "the line spinner is one shape, not a ring of them");
        let s = spinners[0];
        assert_eq!(s.size[0], (LINE_LEN_PT * m.scale) as f32);
        assert_eq!(s.size[1], (LINE_WIDTH_PT * m.scale) as f32);
        assert_eq!(
            s.radius,
            (LINE_WIDTH_PT * m.scale / 2.0) as f32,
            "half the width is what makes the cap round"
        );
    }

    /// §6: four dots, all on the same orbit, each a phase apart. They sit at the same
    /// origin — the shader displaces them, so the element does no trigonometry.
    #[test]
    fn the_orbit_is_four_dots_the_shader_places() {
        let (list, m, _) = draw_model();
        let dots: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::ORBIT)
            .collect();
        assert_eq!(dots.len(), 4);
        assert!(
            dots.windows(2).all(|w| w[0].origin == w[1].origin),
            "the element placed the dots itself instead of leaving it to the curve"
        );
        let radius = (ORBIT_RADIUS_PT * m.scale).round() as u32;
        for (index, dot) in dots.iter().enumerate() {
            let param = shape_anim::param(dot.anim);
            assert_eq!(param & 0xf, index as u32, "dot {index} has the wrong phase");
            assert_eq!(param >> 4, radius, "dot {index} is on the wrong orbit");
        }
    }

    /// §6: "These four words are the canonical state vocabulary; use them everywhere."
    /// Each is a pill in its own role — §2 rule 1, the colour lives on the marker.
    #[test]
    fn the_four_lifecycle_states_are_pills_in_their_own_roles() {
        let (list, _, theme) = draw_model();
        for state in Lifecycle::ALL {
            assert!(
                list.shapes
                    .iter()
                    .any(|s| s.fill == state.role().at(&theme, 0.13)),
                "{} has no pill in its role",
                state.label()
            );
        }
        assert_eq!(Lifecycle::ALL.map(Lifecycle::label), ["queued", "running", "done", "failed"]);
    }
}
