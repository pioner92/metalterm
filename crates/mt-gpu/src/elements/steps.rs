//! `steps` — Task list (OUTPUT_ELEMENTS §6, PROGRESS).

use crate::elements::kit::{Kit, Rect, Role, Truncate};
use crate::shape::{ShapeInstance, shape_anim};

/// The running arc (§6): radius 5 pt, 1.8 pt thick.
const ARC_RADIUS_PT: f64 = 5.0;
const ARC_THICKNESS_PT: f64 = 1.8;
/// A completed step's tick, and a pending step's dot.
const TICK: &str = "\u{2713}";
const PENDING: &str = "\u{b7}";
/// §6: a pending step's marker sits at 0.45 alpha.
const PENDING_ALPHA: f32 = 0.45;

/// Where one step is in its life. Uses [`Lifecycle`](crate::elements::activity::Lifecycle)'s
/// vocabulary — `done`, `running`, `queued` — rather than inventing a second set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Done,
    Running,
    Pending,
}

#[derive(Debug, Clone, Copy)]
pub struct Step<'a> {
    pub label: &'a str,
    pub state: State,
    /// For a done step its duration, for a running one its live elapsed. Pre-formatted:
    /// a `format!` here would allocate on every frame the arc turns.
    pub time: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct Steps<'a> {
    pub steps: &'a [Step<'a>],
    pub caption: &'a str,
}

/// Draws the element.
///
/// The only thing that changes between frames is a running step's elapsed text, once a
/// second. The arc turns in the shader, so it costs nothing.
pub fn draw(kit: &mut Kit, rect: Rect, model: &Steps) {
    let m = kit.metrics();
    let baseline = kit.body_baseline();
    let left = rect.x + m.pad;
    let right = rect.right() - m.pad;

    let fg = Role::Fg.color(kit.theme());
    let dim = Role::Dim.color(kit.theme());
    let ok = Role::Ok.color(kit.theme());
    let accent = Role::Accent.color(kit.theme());
    let pending_ink = Role::Dim.at(kit.theme(), PENDING_ALPHA);

    // The caption owns the bottom band, so the list stops a pitch short of it.
    let usable = rect.h - m.row_pitch;
    let visible = ((usable / m.row_pitch).floor().max(0.0) as usize).min(model.steps.len());

    // The marker column is one cell; labels share the column after it.
    let text_left = left + m.cell_w * 2.0;

    for (index, step) in model.steps.iter().take(visible).enumerate() {
        let top = rect.y + index as f64 * m.row_pitch;
        let y = top + baseline;

        // The time is laid out first, so the label knows where to stop.
        let time_w = if step.time.is_empty() {
            0.0
        } else {
            let w = kit.body_width(step.time);
            kit.body(step.time, [right - w, y], dim);
            w + m.cell_w
        };

        match step.state {
            State::Done => {
                kit.body(TICK, [left, y], ok);
            }
            State::Running => arc(kit, left + m.cell_w / 2.0, top + m.row_pitch / 2.0, accent),
            State::Pending => {
                kit.body(PENDING, [left, y], pending_ink);
            }
        }

        // §6: a pending step's label is dimmed too — the row reads as not-yet-started
        // at a glance, without colouring the message by state.
        let ink = match step.state {
            State::Done | State::Running => fg,
            State::Pending => pending_ink,
        };
        kit.body_truncated(
            step.label,
            [text_left, y],
            ink,
            right - time_w - text_left,
            Truncate::Tail,
        );
    }

    kit.caption(model.caption, rect);
}

/// The rotating arc that marks a running step.
fn arc(kit: &mut Kit, cx: f64, cy: f64, color: u32) {
    let m = kit.metrics();
    let thickness = ARC_THICKNESS_PT * m.scale;
    // The box holds the ring plus its stroke; the shader derives the radius from it.
    let extent = (ARC_RADIUS_PT * m.scale + thickness / 2.0) * 2.0;
    kit.push_shape(ShapeInstance {
        origin: [(cx - extent / 2.0) as f32, (cy - extent / 2.0) as f32],
        size: [extent as f32, extent as f32],
        radius: 0.0,
        stroke_w: thickness as f32,
        fill: color,
        stroke_col: 0,
        grad_to: 0,
        birth_ms: 0,
        anim: shape_anim::ARC,
        square_corners: 0,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};
    use mt_core::default_theme;

    const SCALE: f64 = 2.0;

    fn model() -> Steps<'static> {
        Steps {
            steps: &[
                Step { label: "Resolve dependencies", state: State::Done, time: "0.42s" },
                Step { label: "Compile mt-core", state: State::Done, time: "3.10s" },
                Step { label: "Compile mt-gpu", state: State::Running, time: "0:04.2" },
                Step { label: "Link and sign", state: State::Pending, time: "" },
            ],
            caption: "a running step turns; a pending one waits",
        }
    }

    fn draw_model(model: &Steps, width: f64) -> (DrawList, Metrics, mt_core::Theme) {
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

    /// §6: a running step is marked by a rotating arc — the only moving part, and it is
    /// geometry, not a swapped glyph (§7.1).
    #[test]
    fn only_the_running_step_carries_an_arc() {
        let (list, m, _) = draw_model(&model(), 900.0);
        let arcs: Vec<_> = list
            .shapes
            .iter()
            .filter(|s| shape_anim::kind(s.anim) == shape_anim::ARC)
            .collect();
        assert_eq!(arcs.len(), 1, "one running step, one arc");
        assert_eq!(
            arcs[0].stroke_w,
            (ARC_THICKNESS_PT * m.scale) as f32,
            "the arc is 1.8 pt thick"
        );
        assert!(
            (f64::from(arcs[0].size[0]) - f64::from(arcs[0].size[1])).abs() < 0.01,
            "the arc's box must be square or the ring would be an ellipse"
        );
    }

    /// §6: completed steps take `ok`, pending ones sit at 0.45 dim — and a pending
    /// **label** is dimmed with its marker, so the row reads as not-started without
    /// colouring the message by state (§2 rule 1).
    #[test]
    fn state_lives_on_the_marker_and_the_pending_row_is_dimmed() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let ok = Role::Ok.color(&theme);
        let pending = Role::Dim.at(&theme, PENDING_ALPHA);

        assert_eq!(
            list.glyphs.iter().filter(|g| g.color == ok).count(),
            2,
            "two done steps, two ticks — and nothing else in `ok`"
        );
        let pending_glyphs = list.glyphs.iter().filter(|g| g.color == pending).count();
        assert!(
            pending_glyphs > 1,
            "the pending label should be dimmed along with its dot, got {pending_glyphs}"
        );
    }

    /// The label must stop before the time column. Same overprint guard as every other
    /// element in the catalogue.
    #[test]
    fn a_long_label_never_runs_under_the_time() {
        let long = Steps {
            steps: &[Step {
                label: "Compile a crate with a truly preposterous name, on and on",
                state: State::Running,
                time: "0:04.2",
            }],
            ..model()
        };
        let (list, m, theme) = draw_model(&long, 620.0);
        let dim = Role::Dim.color(&theme);
        let time_left = list
            .glyphs
            .iter()
            .filter(|g| g.color == dim)
            .map(|g| g.origin[0])
            .fold(f32::MAX, f32::min);
        let label_right = list
            .glyphs
            .iter()
            .filter(|g| g.color == Role::Fg.color(&theme))
            .map(|g| g.origin[0])
            .fold(f32::MIN, f32::max);
        assert!(
            label_right < time_left,
            "the label ran into the time: {label_right} vs {time_left}"
        );
        assert!(time_left < (620.0 - m.pad) as f32);
    }

    /// A pending step has no time yet, and must not reserve a column for one.
    #[test]
    fn a_pending_step_shows_no_time() {
        let (list, _, theme) = draw_model(&model(), 900.0);
        let pending = Role::Dim.at(&theme, PENDING_ALPHA);
        let pending_row_y = list
            .glyphs
            .iter()
            .filter(|g| g.color == pending)
            .map(|g| g.origin[1])
            .fold(f32::MIN, f32::max);
        let dim = Role::Dim.color(&theme);
        assert!(
            !list
                .glyphs
                .iter()
                .any(|g| g.color == dim && (g.origin[1] - pending_row_y).abs() < 0.01),
            "something was drawn in the time column of a pending step"
        );
    }
}
