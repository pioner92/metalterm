//! `tests` — Test run (OUTPUT_ELEMENTS §6, PROGRESS).
//!
//! Named `tests_run` because `tests` is what every module calls its test submodule.

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::ShapeInstance;

/// §6: one segmented bar, `h = 10`, radius 5, 1.5 pt gaps.
const BAR_H_PT: f64 = 10.0;
const BAR_RADIUS_PT: f64 = 5.0;
const GAP_PT: f64 = 1.5;
/// The legend swatches under it.
const SWATCH_PT: f64 = 7.0;
const CROSS: &str = "\u{2717}";

/// The three outcomes, in the order the bar lays them out.
///
/// Roles are §6's: passed `ok`, failed `error`, skipped `dim`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
    Skipped,
}

impl Outcome {
    pub const ALL: [Self; 3] = [Self::Passed, Self::Failed, Self::Skipped];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub const fn role(self) -> Role {
        match self {
            Self::Passed => Role::Ok,
            Self::Failed => Role::Err,
            Self::Skipped => Role::Dim,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TestRun<'a> {
    pub command: &'a str,
    /// `"4.21s"`, pre-formatted.
    pub wall_time: &'a str,
    /// Counts in [`Outcome::ALL`] order.
    pub counts: [u32; 3],
    /// Names of the failing tests, listed under the legend.
    pub failures: &'a [&'a str],
    pub caption: &'a str,
}

/// Draws the element.
pub fn draw(kit: &mut Kit, rect: Rect, model: &TestRun) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;
    let width = right - left;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());

    // ---- command, wall time right-aligned ----
    let head_y = rect.y + baseline;
    let time_w = kit.body_width(model.wall_time);
    kit.body(model.wall_time, [right - time_w, head_y], dim);
    kit.body_truncated(
        model.command,
        [left, head_y],
        fg,
        width - time_w - m.cell_w,
        Truncate::Tail,
    );

    // ---- the segmented bar ----
    let total: u32 = model.counts.iter().sum();
    let bar_h = BAR_H_PT * m.scale;
    let bar_y = rect.y + m.row_pitch + (m.row_pitch - bar_h) / 2.0;
    let gap = GAP_PT * m.scale;

    if total > 0 {
        // Gaps only between segments that exist, so a run with no failures is not left
        // with a hole where the failed segment would have been.
        let present = model.counts.iter().filter(|&&n| n > 0).count();
        let usable = width - gap * (present.saturating_sub(1)) as f64;

        // Every outcome that happened is at least one cap wide. Strict proportionality
        // makes two failures out of 490 a three-pixel sliver — technically honest and
        // unreadable — and the kit has already settled this question once: `track` uses
        // `max(h, w·progress)` so a bar that has barely started still reads as a bar.
        // Same rule, same reason. Recorded as a deviation from §6's "widths
        // proportional to counts".
        let floor = bar_h.min(usable / present.max(1) as f64);
        let shared = (usable - floor * present as f64).max(0.0);

        let mut x = left;
        for (index, outcome) in Outcome::ALL.iter().enumerate() {
            let count = model.counts[index];
            if count == 0 {
                continue;
            }
            let w = floor + shared * f64::from(count) / f64::from(total);
            kit.push_shape(ShapeInstance {
                origin: [x as f32, bar_y as f32],
                size: [w as f32, bar_h as f32],
                radius: (BAR_RADIUS_PT * m.scale) as f32,
                stroke_w: 0.0,
                fill: outcome.role().at(kit.theme(), 0.78),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
            x += w + gap;
        }
    }

    // ---- the legend ----
    let legend_y = rect.y + m.row_pitch * 2.0;
    let swatch = SWATCH_PT * m.scale;
    let mut x = left;
    for (index, outcome) in Outcome::ALL.iter().enumerate() {
        kit.push_shape(ShapeInstance {
            origin: [x as f32, (legend_y + (m.row_pitch - swatch) / 2.0) as f32],
            size: [swatch as f32, swatch as f32],
            radius: (swatch / 2.0) as f32,
            stroke_w: 0.0,
            fill: outcome.role().at(kit.theme(), 0.78),
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: 0,
            square_corners: 0,
        });
        x += swatch + m.cell_w * 0.5;
        // The count and its word, dim — the swatch already carries the role.
        let text = outcome.label();
        x += kit.body(text, [x, legend_y + baseline], dim) + m.cell_w;
        let _ = index;
    }

    // ---- failing test names ----
    let err = Role::Err.color(kit.theme());
    let first = rect.y + m.row_pitch * 3.0;
    let room = ((rect.h - m.row_pitch - (first - rect.y)) / m.row_pitch)
        .floor()
        .max(0.0) as usize;
    for (index, name) in model.failures.iter().take(room).enumerate() {
        let y = first + index as f64 * m.row_pitch + baseline;
        kit.body(CROSS, [left, y], err);
        kit.body_truncated(
            name,
            [left + m.cell_w * 2.0, y],
            fg,
            width - m.cell_w * 2.0,
            Truncate::Tail,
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

    fn model() -> TestRun<'static> {
        TestRun {
            command: "cargo test --workspace",
            wall_time: "4.21s",
            counts: [482, 2, 6],
            failures: &["golden::a_rotating_arc_has_a_gap", "kit::a_caption_follows"],
            caption: "widths are the counts, not a guess",
        }
    }

    fn draw_model(model: &TestRun, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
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
                model,
            );
        }
        (list, m, theme)
    }

    fn segments(list: &DrawList, m: Metrics, theme: &mt_core::Theme) -> Vec<ShapeInstance> {
        let bar_h = (BAR_H_PT * m.scale) as f32;
        list.shapes
            .iter()
            .filter(|s| {
                s.size[1] == bar_h
                    && Outcome::ALL
                        .iter()
                        .any(|o| s.fill == o.role().at(theme, 0.78))
            })
            .copied()
            .collect()
    }

    /// §6: "widths proportional to counts". A bar that showed three equal thirds would
    /// say nothing at all.
    #[test]
    fn the_segment_widths_are_the_counts() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let segs = segments(&list, m, &theme);
        assert_eq!(segs.len(), 3);

        // Each present outcome carries one cap, and the rest of the bar is shared out
        // by count — so the proportion is exact once the floors are taken back off.
        let bar_h = BAR_H_PT * m.scale;
        let widths: Vec<f64> = segs.iter().map(|s| f64::from(s.size[0])).collect();
        let shared: f64 = widths.iter().map(|w| w - bar_h).sum();
        let passed = (widths[0] - bar_h) / shared;
        assert!(
            (passed - 482.0 / 490.0).abs() < 0.005,
            "the shared part of the passed segment is {passed}, not 482/490"
        );
        assert!(
            widths[1] < widths[2],
            "two failures must read narrower than six skips"
        );
        for (index, w) in widths.iter().enumerate() {
            assert!(
                *w >= bar_h - 0.01,
                "segment {index} is {w} wide — an outcome that happened must be visible"
            );
        }
    }

    /// A run with no failures gets no failed segment — and no gap where one would be.
    #[test]
    fn an_absent_outcome_leaves_no_segment_and_no_gap() {
        let clean = TestRun {
            counts: [490, 0, 0],
            failures: &[],
            ..model()
        };
        let (list, m, theme) = draw_model(&clean, 900.0);
        let segs = segments(&list, m, &theme);
        assert_eq!(segs.len(), 1, "one outcome, one segment");
        assert!(
            (f64::from(segs[0].size[0]) - (900.0 - 2.0 * m.pad)).abs() < 0.01,
            "a single segment must fill the bar with no gap taken out"
        );
        let _ = m;
    }

    /// §6: a legend of 7 pt swatches, one per outcome, each in its own role.
    #[test]
    fn the_legend_has_one_swatch_per_outcome() {
        let (list, m, theme) = draw_model(&model(), 900.0);
        let swatch = (SWATCH_PT * m.scale) as f32;
        for outcome in Outcome::ALL {
            assert!(
                list.shapes.iter().any(|s| s.size == [swatch, swatch]
                    && s.fill == outcome.role().at(&theme, 0.78)),
                "{} has no legend swatch",
                outcome.label()
            );
        }
    }

    /// §6: failing test names are listed with `✗` in error — the role on the marker,
    /// the name in `f` (§2 rule 1).
    #[test]
    fn failures_are_listed_with_an_error_marker_and_a_neutral_name() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let err = Role::Err.color(&theme);
        assert_eq!(
            list.glyphs.iter().filter(|g| g.color == err).count(),
            2,
            "one `✗` per failure, and nothing else in error"
        );
        assert!(
            list.glyphs.iter().any(|g| g.color == Role::Fg.color(&theme)),
            "the failing names must not be coloured by their state"
        );
    }

    /// An empty run must not divide by zero.
    #[test]
    fn a_run_with_no_tests_draws_no_bar() {
        let empty = TestRun {
            counts: [0, 0, 0],
            failures: &[],
            ..model()
        };
        let (list, m, theme) = draw_model(&empty, 900.0);
        assert!(segments(&list, m, &theme).is_empty());
    }
}
