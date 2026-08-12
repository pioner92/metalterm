//! `chart` — Charts (OUTPUT_ELEMENTS §6, CHROME).
//!
//! §6: "All three come from one vertex buffer; **no glyph work**." The line, its fill,
//! the bar row and the meter stack are geometry end to end — the only text on the card
//! is its caption.

use crate::elements::kit::{Kit, Rect, Role, TrackStyle};
use crate::shape::{ShapeInstance, shape_anim};

/// §6: the fill under the line runs `accent 0.22 → 0`.
const FILL_TOP: f32 = 0.22;
/// The plotted line's own weight, points.
const LINE_PT: f64 = 1.6;

#[derive(Debug, Clone, Copy)]
pub struct Meter<'a> {
    pub label: &'a str,
    pub value: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct Chart<'a> {
    /// Samples in 0…1, left to right.
    pub line: &'a [f32],
    /// The weekday row, also 0…1.
    pub bars: &'a [f32],
    pub meters: &'a [Meter<'a>],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Chart) {
    let m = kit.metrics();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    // The meter stack takes the right third; the plot and the bar row share the left.
    let meter_w = ((right - left) * 0.30).max(m.cell_w * 8.0);
    let plot_right = right - meter_w - m.cell_w * 2.0;
    let plot_top = rect.y + m.row_pitch * 0.5;
    let plot_h = m.row_pitch * 2.4;
    let axis = plot_top + plot_h;

    let accent = Role::Accent.color(kit.theme());

    // ---- the area fill, then the line over it ----
    //
    // One column per sample: a rect from the sample down to the axis, fading downward.
    // The gradient is per column rather than anchored to the plot box, because the
    // pipeline has no clip — a short column fades over a shorter run, which reads as
    // intended and costs one instance either way.
    if model.line.len() > 1 {
        let step = (plot_right - left) / (model.line.len() - 1) as f64;
        let top = Role::Accent.at(kit.theme(), FILL_TOP);
        let bottom = Role::Accent.at(kit.theme(), 0.0);

        for (index, sample) in model.line.iter().enumerate() {
            let x = left + index as f64 * step;
            let y = axis - f64::from(*sample) * plot_h;
            kit.push_shape(ShapeInstance {
                origin: [(x - step / 2.0) as f32, y as f32],
                size: [step as f32, (axis - y) as f32],
                radius: 0.0,
                stroke_w: 0.0,
                fill: top,
                stroke_col: 0,
                grad_to: bottom,
                birth_ms: 0,
                anim: shape_anim::VERTICAL,
                square_corners: 0,
            });
        }

        // The line itself: one capsule per segment, rotated to its own slope. A polyline
        // needs an arbitrary angle, which is what `ROTATE` exists for.
        let weight = LINE_PT * m.scale;
        for pair in model.line.windows(2).enumerate() {
            let (index, samples) = pair;
            let x0 = left + index as f64 * step;
            let x1 = x0 + step;
            let y0 = axis - f64::from(samples[0]) * plot_h;
            let y1 = axis - f64::from(samples[1]) * plot_h;

            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = dx.hypot(dy);
            let angle = dy.atan2(dx);
            kit.push_shape(ShapeInstance {
                origin: [
                    ((x0 + x1) / 2.0 - len / 2.0) as f32,
                    ((y0 + y1) / 2.0 - weight / 2.0) as f32,
                ],
                size: [len as f32, weight as f32],
                radius: (weight / 2.0) as f32,
                stroke_w: 0.0,
                fill: accent,
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: shape_anim::rotate(angle),
                square_corners: 0,
            });
        }
    }

    // ---- the weekday bar row ----
    let bar_top = axis + m.row_pitch * 0.6;
    let bar_h = m.row_pitch * 1.2;
    if !model.bars.is_empty() {
        let slot = (plot_right - left) / model.bars.len() as f64;
        let width = slot * 0.62;
        for (index, value) in model.bars.iter().enumerate() {
            let h = (bar_h * f64::from(value.clamp(0.0, 1.0))).max(m.hairline * 2.0);
            kit.push_shape(ShapeInstance {
                origin: [
                    (left + index as f64 * slot + (slot - width) / 2.0) as f32,
                    (bar_top + bar_h - h) as f32,
                ],
                size: [width as f32, h as f32],
                radius: (m.chip_radius / 2.0) as f32,
                stroke_w: 0.0,
                // §2: the peak takes `warn`, which is the role's own meaning.
                fill: if *value >= 0.99 {
                    Role::Warn.at(kit.theme(), 0.78)
                } else {
                    Role::Accent.at(kit.theme(), 0.55)
                },
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
        }
    }

    // ---- the meter stack, on the kit's own `track` ----
    let meter_h = 6.0 * m.scale;
    for (index, meter) in model.meters.iter().enumerate() {
        let y = plot_top + index as f64 * m.row_pitch;
        kit.track(
            right - meter_w,
            y,
            meter_w,
            meter_h,
            meter.value,
            Role::Accent,
            TrackStyle::Plain,
        );
    }

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Chart<'static> {
        Chart {
            line: &[0.20, 0.35, 0.28, 0.52, 0.61, 0.48, 0.72, 0.90, 0.66],
            bars: &[0.4, 0.55, 0.3, 0.8, 1.0, 0.62, 0.25],
            meters: &[
                Meter { label: "cpu", value: 0.62 },
                Meter { label: "mem", value: 0.41 },
                Meter { label: "gpu", value: 0.18 },
            ],
            caption: "one vertex buffer, no glyph work",
        }
    }

    fn draw_model(model: &Chart) -> (DrawList, Metrics, mt_core::Theme) {
        let mut atlas = Atlas::new(FontSet::new(15.0, SCALE).expect("no usable monospace font"));
        let mut faces = UiFaces::default();
        let mut list = DrawList::default();
        let theme = default_theme();
        let m = Metrics::new(SCALE, 9.0 * SCALE, 24.0 * SCALE);
        {
            let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
            draw(
                &mut kit,
                Rect { x: 0.0, y: 0.0, w: 900.0, h: 8.0 * 24.0 * SCALE },
                model,
            );
        }
        (list, m, theme)
    }

    /// §6: "**no glyph work**". The only text on the card is its caption — everything
    /// the chart itself draws is geometry.
    #[test]
    fn the_chart_draws_no_glyphs_of_its_own() {
        let (list, _, theme) = draw_model(&model());
        let caption = Role::Dim.at(&theme, 0.5);
        assert!(
            list.glyphs.iter().all(|g| g.color == caption),
            "the chart drew text that is not its caption"
        );
    }

    /// §6: the fill under the line runs `accent 0.22 → 0`, **downward**. Horizontal
    /// would fade the plot left to right, which says nothing about the data.
    #[test]
    fn the_area_fill_fades_downward_from_the_line() {
        let (list, _, theme) = draw_model(&model());
        let top = Role::Accent.at(&theme, FILL_TOP);
        let columns: Vec<_> = list.shapes.iter().filter(|s| s.fill == top).collect();
        assert_eq!(columns.len(), model().line.len(), "one column per sample");
        for column in columns {
            assert!(
                shape_anim::is_vertical(column.anim),
                "a fill column fades sideways"
            );
            assert_eq!(
                column.grad_to & 0xff,
                0,
                "the fill does not reach zero at the axis"
            );
        }
    }

    /// A polyline is capsules at their own slopes — a rising segment and a falling one
    /// must carry different angles, or the plot is a staircase.
    #[test]
    fn each_line_segment_carries_its_own_slope() {
        let (list, _, theme) = draw_model(&model());
        let accent = Role::Accent.color(&theme);
        let segments: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.fill == accent && shape_anim::kind(s.anim) == shape_anim::ROTATE)
            .collect();
        assert_eq!(segments.len(), model().line.len() - 1);

        // Samples 0→1 rise and 1→2 fall: their angles must differ in sign about zero.
        let angle = |s: &ShapeInstance| f64::from(shape_anim::param(s.anim)) / 1000.0;
        let rising = angle(segments[0]);
        let falling = angle(segments[1]);
        assert_ne!(rising, falling, "two segments of opposite slope share an angle");
    }

    /// §6: the meter stack is the kit's `track()` — the same object as a `progress` bar,
    /// not a second kind of meter.
    #[test]
    fn the_meters_are_the_kits_track() {
        let (list, _, theme) = draw_model(&model());
        let groove = Role::Fg.at(&theme, 0.08);
        assert_eq!(
            list.shapes.iter().filter(|s| s.fill == groove).count(),
            model().meters.len(),
            "a meter is missing its groove"
        );
    }

    /// A bar at its peak takes `warn` — §2's role meaning, not a brighter accent.
    #[test]
    fn the_peak_bar_takes_the_warn_role() {
        let (list, _, theme) = draw_model(&model());
        assert_eq!(
            list.shapes
                .iter()
                .filter(|s| s.fill == Role::Warn.at(&theme, 0.78))
                .count(),
            1,
            "exactly one bar is at the peak in this data"
        );
    }

    /// A zero bar must still be visible — the same rule `track` and `tests` follow, so
    /// "no requests that day" reads as a bar rather than as missing data.
    #[test]
    fn a_zero_bar_is_still_drawn() {
        let flat = Chart {
            bars: &[0.0, 0.0, 0.0],
            ..model()
        };
        let (list, m, theme) = draw_model(&flat);
        let bars: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| s.fill == Role::Accent.at(&theme, 0.55))
            .collect();
        assert_eq!(bars.len(), 3);
        for bar in bars {
            assert!(
                f64::from(bar.size[1]) >= m.hairline * 2.0 - 0.01,
                "a zero bar vanished"
            );
        }
    }
}
