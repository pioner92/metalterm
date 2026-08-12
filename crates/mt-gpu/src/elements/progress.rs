//! `progress` — Progress (OUTPUT_ELEMENTS §6, PROGRESS).

use crate::elements::kit::{Kit, Rect, Role, TrackStyle, Truncate};
use crate::shape::{ShapeInstance, shape_anim};

/// Determinate bar height, points (§3.2: `h = 8` for a primary bar).
const BAR_H_PT: f64 = 8.0;
/// Indeterminate bar height, points (§3.2: `4–5` for secondary bars).
const THIN_H_PT: f64 = 4.0;
/// The travelling segment is `0.32·w` (§6).
const SEGMENT_FRACTION: f64 = 0.32;

/// Either a known fraction, or no idea how long this will take.
#[derive(Debug, Clone, Copy)]
pub enum Amount {
    /// 0…1.
    Determinate(f32),
    Indeterminate,
}

#[derive(Debug, Clone, Copy)]
pub struct Progress<'a> {
    pub label: &'a str,
    pub amount: Amount,
    /// `"64%"`, pre-formatted — a `format!` here would allocate every frame.
    pub percent: &'a str,
    /// Rate and ETA, e.g. `"12.4 MB/s · 41s left"`. Pre-formatted, same reason.
    pub detail: &'a str,
    pub caption: &'a str,
}

/// Draws the element.
///
/// Both bars animate in the shader — the specular sweep is a fragment term on the fill,
/// the indeterminate traverse a vertex offset — so a running bar uploads nothing per
/// frame. Only the percent text changes, and only when the model does.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Progress) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.x + rect.w - m.pad;
    let width = right - left;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let accent_text = Role::Accent.color(kit.theme());

    // ---- label, with the percent right-aligned in accent ----
    let line_y = rect.y + baseline;
    let percent_w = kit.body_width(model.percent);
    kit.body_truncated(
        model.label,
        [left, line_y],
        fg,
        width - percent_w - m.cell_w,
        Truncate::Tail,
    );
    kit.body(model.percent, [right - percent_w, line_y], accent_text);

    // ---- the bar ----
    let bar_y = rect.y + m.row_pitch + (m.row_pitch - BAR_H_PT * m.scale) / 2.0;
    match model.amount {
        Amount::Determinate(progress) => {
            let h = BAR_H_PT * m.scale;
            // One `track`, told what kind of fill it is: the groove, the gradient and
            // the sweep all belong to the primitive, not to this element.
            kit.track(
                left,
                bar_y,
                width,
                h,
                progress,
                Role::Accent,
                TrackStyle::Progress,
            );
        }
        Amount::Indeterminate => {
            let h = THIN_H_PT * m.scale;
            let y = rect.y + m.row_pitch + (m.row_pitch - h) / 2.0;
            // Groove first, then the travelling segment over it.
            kit.push_shape(ShapeInstance {
                origin: [left as f32, y as f32],
                size: [width as f32, h as f32],
                radius: (h / 2.0) as f32,
                stroke_w: 0.0,
                fill: Role::Fg.at(kit.theme(), 0.08),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: 0,
                square_corners: 0,
            });
            let segment = width * SEGMENT_FRACTION;
            kit.push_shape(ShapeInstance {
                origin: [left as f32, y as f32],
                size: [segment as f32, h as f32],
                radius: (h / 2.0) as f32,
                stroke_w: 0.0,
                fill: Role::Accent.at(kit.theme(), 0.78),
                stroke_col: 0,
                grad_to: 0,
                birth_ms: 0,
                anim: shape_anim::indeterminate(width - segment),
                square_corners: 0,
            });
        }
    }

    // ---- rate and ETA, underneath ----
    kit.body_truncated(
        model.detail,
        [left, rect.y + m.row_pitch * 2.0 + baseline],
        dim,
        width,
        Truncate::Tail,
    );

    kit.caption(model.caption, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model(amount: Amount) -> Progress<'static> {
        Progress {
            label: "Downloading rust-analyzer",
            amount,
            percent: "64%",
            detail: "12.4 MB/s \u{b7} 41s left",
            caption: "the fill width is a vertex attribute",
        }
    }

    fn draw_model(model: &Progress, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// §6: the determinate fill carries a left→right gradient `accent 0.55 → 0.95` and
    /// the specular sweep. Both belong to `track`, so an element cannot get them wrong.
    #[test]
    fn the_determinate_fill_is_a_gradient_carrying_the_sweep() {
        let (list, _, theme) = draw_model(&model(Amount::Determinate(0.64)), 900.0);
        let fill = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Accent.at(&theme, 0.55))
            .expect("no gradient fill");
        assert_eq!(fill.grad_to, Role::Accent.at(&theme, 0.95));
        assert_eq!(shape_anim::kind(fill.anim), shape_anim::SWEEP);
    }

    /// §3.2: the fill width **is** the geometry. A bar at 64 % is 64 % of the groove,
    /// not a re-rasterised string of blocks.
    #[test]
    fn the_fill_width_is_the_progress() {
        let (list, m, theme) = draw_model(&model(Amount::Determinate(0.64)), 900.0);
        let groove = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, 0.08))
            .expect("no groove");
        let fill = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Accent.at(&theme, 0.55))
            .unwrap();
        let ratio = f64::from(fill.size[0]) / f64::from(groove.size[0]);
        assert!((ratio - 0.64).abs() < 0.001, "the bar reads {ratio}, not 0.64");
        assert_eq!(groove.size[1], (BAR_H_PT * m.scale) as f32, "a primary bar is h = 8");
    }

    /// §6: indeterminate is a `0.32·w` segment on a thinner track, traversing in the
    /// vertex stage — so it animates without touching a buffer.
    #[test]
    fn the_indeterminate_segment_is_a_third_of_the_track_and_travels() {
        let (list, m, theme) = draw_model(&model(Amount::Indeterminate), 900.0);
        let groove = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Fg.at(&theme, 0.08))
            .expect("no groove");
        let segment = list
            .shapes
            .iter()
            .find(|s| s.fill == Role::Accent.at(&theme, 0.78))
            .expect("no segment");

        assert_eq!(groove.size[1], (THIN_H_PT * m.scale) as f32, "a secondary bar is h = 4");
        let fraction = f64::from(segment.size[0]) / f64::from(groove.size[0]);
        assert!(
            (fraction - SEGMENT_FRACTION).abs() < 0.001,
            "the segment is {fraction} of the track, not 0.32"
        );
        assert_eq!(shape_anim::kind(segment.anim), shape_anim::INDETERMINATE);
        // It must travel exactly the room it has, or it would overshoot the groove.
        let travel = f64::from(shape_anim::param(segment.anim));
        let room = f64::from(groove.size[0] - segment.size[0]);
        assert!((travel - room).abs() < 1.0, "travel {travel} against room {room}");
    }

    /// The percent is accent and right-aligned; the label stops before it.
    #[test]
    fn the_label_never_runs_under_the_percent() {
        let long = Progress {
            label: "Downloading a package with an extremely long name indeed, truly",
            ..model(Amount::Determinate(0.5))
        };
        let (list, m, theme) = draw_model(&long, 620.0);
        let accent = Role::Accent.color(&theme);
        let percent_left = list
            .glyphs
            .iter()
            .filter(|g| g.color == accent)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        let label_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Fg.color(&theme))
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            label_right < percent_left,
            "the label ran into the percent: {label_right} vs {percent_left}"
        );
        assert!(percent_left < (620.0 - m.pad) as f32);
    }
}
