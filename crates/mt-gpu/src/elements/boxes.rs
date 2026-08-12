//! `box` — Box drawing (OUTPUT_ELEMENTS §6, CHROME).
//!
//! Named `boxes` because `box` is a reserved word.
//!
//! §6: "Its caption is a claim the artwork must satisfy: **no seams, at any weight**."
//! That is why every frame here is a stroked distance field rather than a run of
//! `│ ─ ┌ ┐` glyphs — adjacent glyphs anti-alias independently and leave a gap at each
//! cell boundary (§3.7). Geometry has no cell boundaries to leave a gap at.

use crate::elements::kit::{Kit, Rect, Role};
use crate::shape::ShapeInstance;

/// §3.7's four weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    /// 1 pt stroke, mitre joins.
    Single,
    /// 2 pt stroke.
    Heavy,
    /// 1 pt stroke, corner radius 4.
    Round,
    /// Outer rect plus **two independent inner rects**, inset 5, with a 5 pt gap at the
    /// centre. Nothing touches and nothing crosses.
    Double,
}

impl Weight {
    pub const ALL: [Self; 4] = [Self::Single, Self::Heavy, Self::Round, Self::Double];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Heavy => "heavy",
            Self::Round => "round",
            Self::Double => "double",
        }
    }

    const fn stroke_pt(self) -> f64 {
        match self {
            Self::Heavy => 2.0,
            _ => 1.0,
        }
    }

    const fn radius_pt(self) -> f64 {
        match self {
            Self::Round => 4.0,
            _ => 0.0,
        }
    }
}

/// §3.7's double-frame geometry, in points.
const DOUBLE_INSET_PT: f64 = 5.0;
const DOUBLE_GAP_PT: f64 = 5.0;
/// The shading run: `█ ▓ ▒ ░` as coverage, then the quadrants.
const SHADES: [f32; 4] = [1.0, 0.75, 0.5, 0.25];

#[derive(Debug, Clone, Copy)]
pub struct Boxes<'a> {
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Boxes) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let ink = Role::Fg.at(kit.theme(), 0.55);
    let dim = Role::Dim.color(kit.theme());

    // Columns are measured from the widest label, not spaced by a constant — the same
    // rule `cursor` needed and `help` states outright.
    let widest = Weight::ALL
        .iter()
        .map(|w| kit.body_width(w.label()))
        .fold(0.0_f64, f64::max);
    let gap = m.cell_w * 2.0;
    let pitch = ((right - left + gap) / 4.0).max(widest + gap);
    let frame_w = pitch - gap;
    let frame_h = m.row_pitch * 2.0;
    let top = rect.y + m.row_pitch * 0.5;

    for (index, weight) in Weight::ALL.iter().enumerate() {
        let x = left + index as f64 * pitch;
        match weight {
            Weight::Double => double(kit, x, top, frame_w, frame_h, ink),
            _ => kit.frame(
                x,
                top,
                frame_w,
                frame_h,
                weight.stroke_pt(),
                weight.radius_pt(),
                ink,
            ),
        }
        let label_w = kit.body_width(weight.label());
        kit.body(
            weight.label(),
            [x + (frame_w - label_w) / 2.0, top + frame_h + m.row_pitch * 0.7],
            dim,
        );
    }

    // ---- the shading run, on a cell lattice ----
    //
    // §3.7: draw the blocks as rects with dithered coverage, "so a filled region has no
    // seams between cells". Four coverages, then the four quadrants of one cell.
    // Each coverage is drawn as **two adjacent cells**, because that is the claim: a
    // filled region spanning cells has no seam at the boundary between them. Spacing
    // them out would show four blocks and prove nothing.
    let shade_top = rect.y + m.row_pitch * 4.0;
    let mut x = left;
    for coverage in SHADES {
        let ink = Role::Fg.at(kit.theme(), coverage);
        kit.push_shape(fill(x, shade_top, m.cell_w, m.cell_h, ink));
        kit.push_shape(fill(x + m.cell_w, shade_top, m.cell_w, m.cell_h, ink));
        x += m.cell_w * 2.0;
    }
    x += m.cell_w;
    let half_w = m.cell_w / 2.0;
    let half_h = m.cell_h / 2.0;
    for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        kit.push_shape(fill(
            x + dx * half_w,
            shade_top + dy * half_h,
            half_w,
            half_h,
            // Deliberately not a `SHADES` value: the quadrants are a different claim,
            // and sharing an alpha would make them indistinguishable from the ░ block.
            Role::Fg.at(kit.theme(), if ((dx + dy) as u8).is_multiple_of(2) { 0.9 } else { 0.35 }),
        ));
        if dx == 1.0 && dy == 1.0 {
            x += m.cell_w * 1.5;
        }
    }

    let _ = baseline;
    kit.caption(model.caption, rect);
}

/// §3.7's double frame: an outer rect and **two independent inner rects**.
///
/// The inner pair touches neither each other nor the outer rect, and nothing crosses
/// anything — §8 makes that an acceptance criterion, so it is geometry rather than a
/// glyph that happens to look right.
fn double(kit: &mut Kit, x: f64, y: f64, w: f64, h: f64, ink: u32) {
    let m = kit.metrics();
    let inset = DOUBLE_INSET_PT * m.scale;
    let gap = DOUBLE_GAP_PT * m.scale;

    kit.frame(x, y, w, h, 1.0, 0.0, ink);

    let inner_y = y + inset;
    let inner_h = h - inset * 2.0;
    let inner_w = (w - inset * 2.0 - gap) / 2.0;
    kit.frame(x + inset, inner_y, inner_w, inner_h, 1.0, 0.0, ink);
    kit.frame(
        x + inset + inner_w + gap,
        inner_y,
        inner_w,
        inner_h,
        1.0,
        0.0,
        ink,
    );
}

fn fill(x: f64, y: f64, w: f64, h: f64, colour: u32) -> ShapeInstance {
    ShapeInstance {
        origin: [x as f32, y as f32],
        size: [w as f32, h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill: colour,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn draw_model(width: f64) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: width, h: 8.0 * 24.0 * SCALE },
                &Boxes { caption: "no seams, at any weight" },
            );
        }
        (list, m, theme)
    }

    /// Filled shapes exactly one cell across — the shading blocks, and nothing else.
    fn full_cells(list: &DrawList, m: Metrics) -> Vec<ShapeInstance> {
        list.shapes
            .iter()
            .filter(|s| {
                s.stroke_w == 0.0
                    && (f64::from(s.size[0]) - m.cell_w).abs() < 0.01
                    && (f64::from(s.size[1]) - m.cell_h).abs() < 0.01
            })
            .copied()
            .collect()
    }

    fn frames(list: &DrawList) -> Vec<ShapeInstance> {
        list.shapes.iter().filter(|s| s.stroke_w > 0.0).copied().collect()
    }

    /// §3.7: four weights, and **not one of them is a glyph**. A frame drawn from
    /// `│ ─ ┌ ┐` would be text; these are strokes, so a frame cannot seam.
    #[test]
    fn every_frame_is_a_stroke_and_never_a_glyph() {
        let (list, m, _) = draw_model(900.0);
        let f = frames(&list);
        // single + heavy + round + double's three = six strokes.
        assert_eq!(f.len(), 6, "expected six stroked rects, got {}", f.len());

        let heavy = (2.0 * m.scale) as f32;
        assert_eq!(
            f.iter().filter(|s| s.stroke_w == heavy).count(),
            1,
            "exactly one frame is the heavy weight"
        );
        assert_eq!(
            f.iter().filter(|s| s.radius > 0.0).count(),
            1,
            "exactly one frame is rounded"
        );
    }

    /// §8, verbatim: "The `double` frame contains no crossings and no touching
    /// rectangles."
    ///
    /// Asserted as geometry: the two inner rects must be separated horizontally, and
    /// both must sit strictly inside the outer one on every side.
    #[test]
    fn the_double_frame_has_nothing_touching_and_nothing_crossing() {
        let (list, m, _) = draw_model(900.0);
        let f = frames(&list);
        // The double's three are the last three emitted.
        let outer = f[f.len() - 3];
        let (a, b) = (f[f.len() - 2], f[f.len() - 1]);

        let inset = DOUBLE_INSET_PT * m.scale;
        for inner in [a, b] {
            assert!(
                f64::from(inner.origin[0]) >= f64::from(outer.origin[0]) + inset - 0.01,
                "an inner rect touches the outer frame's left edge"
            );
            assert!(
                f64::from(inner.origin[0] + inner.size[0])
                    <= f64::from(outer.origin[0] + outer.size[0]) - inset + 0.01,
                "an inner rect touches the outer frame's right edge"
            );
            assert!(
                f64::from(inner.origin[1]) >= f64::from(outer.origin[1]) + inset - 0.01,
                "an inner rect touches the outer frame's top"
            );
        }

        let gap = f64::from(b.origin[0]) - f64::from(a.origin[0] + a.size[0]);
        assert!(
            (gap - DOUBLE_GAP_PT * m.scale).abs() < 0.01,
            "the inner rects are {gap} apart, not the 5 pt gap §3.7 states"
        );
        assert!(gap > 0.0, "the inner rects touch each other");
    }

    /// §3.7: the shading run is rects at four coverages, not four glyphs — which is what
    /// lets a filled region have no seam between cells.
    #[test]
    fn the_shading_run_is_four_coverages_of_one_cell() {
        let (list, m, theme) = draw_model(900.0);
        for coverage in SHADES {
            let want = Role::Fg.at(&theme, coverage);
            let blocks: Vec<_> = full_cells(&list, m)
                .into_iter()
                .filter(|s| s.fill == want)
                .collect();
            assert!(!blocks.is_empty(), "no block at coverage {coverage}");
            for block in blocks {
                assert_eq!(block.size, [m.cell_w as f32, m.cell_h as f32]);
            }
        }
    }

    /// §3.7's actual claim: "a filled region has no seams between cells". Each coverage
    /// is two **adjacent** cells, and the second must begin exactly where the first
    /// ends — a sub-pixel gap *is* the seam.
    #[test]
    fn adjacent_shaded_cells_share_an_edge_exactly() {
        let (list, m, theme) = draw_model(900.0);
        for coverage in SHADES {
            let want = Role::Fg.at(&theme, coverage);
            let mut pair: Vec<f32> = full_cells(&list, m)
                .into_iter()
                .filter(|s| s.fill == want)
                .map(|s| s.origin[0])
                .collect();
            pair.sort_by(f32::total_cmp);
            assert_eq!(pair.len(), 2, "coverage {coverage} is not a pair of cells");
            assert!(
                (f64::from(pair[1] - pair[0]) - m.cell_w).abs() < 1e-6,
                "coverage {coverage} leaves a seam of {} px",
                f64::from(pair[1] - pair[0]) - m.cell_w
            );
        }
    }

    /// The quadrants are four sub-cell rects that tile one cell exactly — no gap, no
    /// overlap, which is the same no-seam claim at half the scale.
    #[test]
    fn the_quadrants_tile_one_cell_exactly() {
        let (list, m, theme) = draw_model(900.0);
        let quads: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| {
                s.stroke_w == 0.0
                    && (f64::from(s.size[0]) - m.cell_w / 2.0).abs() < 0.01
                    && (f64::from(s.size[1]) - m.cell_h / 2.0).abs() < 0.01
            })
            .collect();
        assert_eq!(quads.len(), 4, "a cell has four quadrants");

        let x0 = quads.iter().map(|q| q.origin[0]).fold(f32::MAX, f32::min);
        let y0 = quads.iter().map(|q| q.origin[1]).fold(f32::MAX, f32::min);
        for q in &quads {
            let dx = f64::from(q.origin[0] - x0);
            let dy = f64::from(q.origin[1] - y0);
            assert!(
                (dx.abs() < 0.01 || (dx - m.cell_w / 2.0).abs() < 0.01)
                    && (dy.abs() < 0.01 || (dy - m.cell_h / 2.0).abs() < 0.01),
                "a quadrant is off the half-cell lattice"
            );
        }
        let _ = theme;
    }
}
