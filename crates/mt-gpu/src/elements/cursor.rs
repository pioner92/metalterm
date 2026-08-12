//! `cursor` — Cursor shapes (OUTPUT_ELEMENTS §6, INPUT).

use crate::elements::kit::{Kit, Rect, Role};
use crate::motion::{CellMetrics, CursorShape};
use crate::shape::ShapeInstance;

/// The specimen cell, points (§6): `20×26`.
const CELL_W_PT: f64 = 20.0;
const CELL_H_PT: f64 = 26.0;
/// Air between specimens, points. The pitch itself is **measured** — a fixed gap
/// overlaps as soon as a label is wider than its cell, which is most of them.
const GAP_PT: f64 = 18.0;
/// Bar weight for the specimens (§6: 2.5 pt, and 1.25 for hollow). Deliberately not the
/// live caret's 2.0 — the handoff gives three different answers and D5 is unsettled, so
/// the card is honest to its own spec without restyling what the user types against.
const THICKNESS_PT: f64 = 2.5;

/// The four shapes the card shows. `Hollow` is the **unfocused-window** shape, not a
/// fifth DECSCUSR mode — the spec is explicit, so the type says so too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Specimen {
    Block,
    Beam,
    Underline,
    Hollow,
}

impl Specimen {
    pub const ALL: [Self; 4] = [Self::Block, Self::Beam, Self::Underline, Self::Hollow];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Beam => "beam",
            Self::Underline => "under",
            Self::Hollow => "hollow",
        }
    }

    const fn shape(self) -> CursorShape {
        match self {
            Self::Block => CursorShape::Block,
            Self::Beam => CursorShape::Bar,
            // Hollow reuses Block's box; the caret primitive strokes it instead.
            Self::Underline => CursorShape::Underline,
            Self::Hollow => CursorShape::Block,
        }
    }

    const fn is_hollow(self) -> bool {
        matches!(self, Self::Hollow)
    }
}

/// One run of selected cells on the sample line below the specimens.
#[derive(Debug, Clone, Copy)]
pub struct SelectionRun {
    pub first: u16,
    pub len: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct Cursor<'a> {
    pub sample: &'a str,
    pub selection: &'a [SelectionRun],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Cursor) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());
    let hairline = kit.theme().d5();

    let cell_w = CELL_W_PT * m.scale;
    let cell_h = CELL_H_PT * m.scale;
    let gap = GAP_PT * m.scale;
    // The specimen cell is its own lattice, not the grid's, so its metrics are derived
    // from it — the caret must sit in the box the card draws, not in the terminal's.
    let metrics = CellMetrics {
        cell_w,
        cell_h,
        baseline: cell_h * 0.78,
        ascent: cell_h * 0.72,
        descent: cell_h * 0.16,
    };

    // The pitch is the wider of the cell and the widest label, plus air. Measured, not
    // assumed: at 15 pt "hollow" is more than twice the width of its own box.
    let widest = Specimen::ALL
        .iter()
        .map(|s| kit.body_width(s.label()))
        .fold(0.0_f64, f64::max);
    let pitch = cell_w.max(widest) + gap;

    let row_top = rect.y + m.row_pitch;
    for (index, specimen) in Specimen::ALL.iter().enumerate() {
        // Each specimen box is centred in its own column.
        let column = left + index as f64 * pitch;
        let x = column + (pitch - gap - cell_w) / 2.0;

        // A hairline cell outline behind each, so the shape reads against its box.
        kit.push_shape(ShapeInstance {
            origin: [x as f32, row_top as f32],
            size: [cell_w as f32, cell_h as f32],
            radius: 0.0,
            stroke_w: m.hairline as f32,
            fill: 0,
            stroke_col: hairline,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });

        kit.caret(
            specimen.shape(),
            [x, row_top, cell_w, cell_h],
            metrics,
            if specimen.is_hollow() { kit.theme().d2() } else { accent },
            THICKNESS_PT,
            specimen.is_hollow(),
            true,
        );

        // The label sits under its specimen, centred.
        let label_w = kit.body_width(specimen.label());
        kit.body(
            specimen.label(),
            [
                column + (pitch - gap - label_w) / 2.0,
                row_top + cell_h + baseline * 0.9,
            ],
            dim,
        );
    }

    // ---- the sample line, with its selection behind the glyphs ----
    let sample_top = row_top + cell_h + m.row_pitch;
    for run in model.selection {
        kit.push_shape(ShapeInstance {
            origin: [
                (left + f64::from(run.first) * m.cell_w) as f32,
                sample_top as f32,
            ],
            size: [
                (f64::from(run.len) * m.cell_w) as f32,
                m.cell_h as f32,
            ],
            // One rounded quad per selected run, on the blueprint's strong selection.
            radius: m.chip_radius as f32,
            stroke_w: 0.0,
            fill: kit.theme().selection_b(),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
    }
    kit.body(model.sample, [left, sample_top + baseline], fg);

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use crate::shape::shape_anim;
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn draw_model() -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        let model = Cursor {
            sample: "select a run of cells",
            selection: &[SelectionRun { first: 7, len: 5 }],
            caption: "hollow is the unfocused window, not a fifth mode",
        };
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 760.0, h: 8.0 * 24.0 * SCALE },
                &model,
            );
        }
        (list, m, theme)
    }

    /// §6: four shapes, and **all** of them blink on the shared caret curve.
    #[test]
    fn all_four_specimens_blink_on_the_shared_curve() {
        let (list, _, _) = draw_model();
        let blinking = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::PULSE)
            .count();
        assert_eq!(blinking, 4, "every specimen must be on the blink curve");
    }

    /// Hollow is an outline, not a fill — that is what makes it read as unfocused.
    #[test]
    fn hollow_is_a_stroke_and_the_others_are_fills() {
        let (list, _, _) = draw_model();
        let carets: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::PULSE)
            .collect();
        let strokes = carets.iter().filter(|s| s.stroke_w > 0.0).count();
        assert_eq!(strokes, 1, "exactly one specimen is hollow");
        let hollow = carets.iter().find(|s| s.stroke_w > 0.0).unwrap();
        assert_eq!(hollow.fill, 0, "a hollow caret has no fill at all");
    }

    /// The beam is a bar on the **left** edge; the underline a bar on the **bottom**.
    /// They share a width or a height with the cell, never both.
    #[test]
    fn the_beam_and_underline_are_bars_on_opposite_edges() {
        let (list, m, _) = draw_model();
        let cell_w = 20.0 * m.scale;
        let carets: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::PULSE && s.stroke_w == 0.0)
            .collect();

        let block = carets[0];
        let beam = carets[1];
        let under = carets[2];

        assert!((f64::from(block.size[0]) - cell_w).abs() < 0.01, "the block fills its cell");
        assert!(f64::from(beam.size[0]) < cell_w * 0.3, "the beam is a narrow bar");
        assert!((f64::from(under.size[0]) - cell_w).abs() < 0.01, "the underline spans the cell");
        assert!(f64::from(under.size[1]) < f64::from(block.size[1]) * 0.3);
        assert!(
            under.origin[1] > block.origin[1],
            "the underline sits at the bottom of the box"
        );
    }

    /// The selection is one rounded `--selB` quad per run, drawn behind
    /// the glyphs — the same rule §3.6 states for match highlights.
    #[test]
    fn the_selection_is_one_rounded_quad_per_run() {
        let (list, m, theme) = draw_model();
        let runs: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.fill == theme.selection_b())
            .collect();
        assert_eq!(runs.len(), 1, "one quad per run, not one per cell");
        assert_eq!(runs[0].radius, m.chip_radius as f32);
        assert!(
            (f64::from(runs[0].size[0]) - 5.0 * m.cell_w).abs() < 0.01,
            "the quad spans exactly the run"
        );
    }

    /// Labels must not run into each other — the failure every element in this
    /// catalogue has had at least once. The pitch is measured from the widest label.
    #[test]
    fn the_specimen_labels_never_overlap() {
        let (list, _, theme) = draw_model();
        let dim = Role::Dim.color(&theme);
        // Label glyphs, left to right; a gap must open between each label's run.
        let mut xs: Vec<f32> = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .collect();
        xs.sort_by(f32::total_cmp);
        assert!(xs.len() >= 20, "the four labels should be 21 glyphs, got {}", xs.len());

        let boxes: Vec<f32> = {
            let mut v: Vec<f32> = list
                .shapes
                .iter()
                .filter(|s| s.stroke_col == theme.d5())
                .map(|s| s.origin[0])
                .collect();
            v.sort_by(f32::total_cmp);
            v
        };
        for pair in boxes.windows(2) {
            assert!(
                pair[1] - pair[0] > 100.0,
                "specimen columns are too close to hold their labels: {pair:?}"
            );
        }
    }

    /// Every specimen sits in its own hairline box, so the shape reads against it.
    #[test]
    fn each_specimen_has_a_hairline_cell_outline() {
        let (list, m, theme) = draw_model();
        let boxes = list
            .shapes
            .iter()
            .filter(|s| s.stroke_col == theme.d5() && s.stroke_w == m.hairline as f32)
            .count();
        assert_eq!(boxes, 4);
    }

    #[test]
    fn focused_shapes_are_accent_and_hollow_is_d2() {
        let (list, _, theme) = draw_model();
        let carets: Vec<_> = list
            .shapes
            .iter()
            .filter(|shape| shape_anim::kind(shape.anim) == shape_anim::PULSE)
            .collect();
        assert_eq!(carets.len(), 4);
        assert!(carets[..3].iter().all(|shape| shape.fill == theme.accent));
        assert_eq!(carets[3].stroke_col, theme.d2());
    }
}
