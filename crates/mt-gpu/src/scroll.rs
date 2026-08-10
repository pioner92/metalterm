//! Sub-line scrolling.
//!
//! The model scrolls in whole lines — a row of cells either is or is not in the
//! viewport. The *picture* does not have to: `RowInfo.y` is a float in device pixels,
//! so shifting the whole grid by a fraction of a cell costs 16 bytes per row and
//! touches no instance data at all. That is the difference between a scroll that steps
//! 24 pixels at a time and one that tracks a finger.
//!
//! Two gestures, two behaviours, and conflating them is what makes scrolling feel wrong:
//!
//! * A **trackpad** reports where the finger is. The finger is the animation, so the
//!   offset follows it exactly — easing here would just be latency.
//! * A **wheel notch** is a discrete event with no journey of its own, so the offset
//!   eases toward it. Without that a notch is a jump.

/// How fast an eased scroll closes the distance to its target.
///
/// Time constant of an exponential approach: after `TAU` seconds roughly 63% of the
/// remaining distance is gone. 55 ms lands a wheel notch in about three frames at
/// 60 Hz — fast enough to feel connected to the wheel, slow enough to read as motion
/// rather than a cut.
const TAU: f64 = 0.055;

/// Below this the animation has arrived; carrying on would burn frames redrawing
/// sub-pixel differences nobody can see.
const EPSILON: f64 = 0.001;

/// Where the viewport is, in lines above the live screen. Fractional.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrollAnimator {
    current: f64,
    target: f64,
}

/// How a viewport position splits into something the model can do and something only
/// the renderer can.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollPlacement {
    /// Whole lines of history the model must show.
    pub lines: usize,
    /// Device pixels to add to every row's `y`. Never positive: the model has been
    /// asked for one line more than strictly visible, and this slides it back up.
    pub shift: f64,
    /// Whether a partial row is needed above the first full one. Without it the top of
    /// the viewport would be a gap for every fractional position.
    pub overscan: bool,
}

impl ScrollAnimator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Position in lines, fractional.
    pub fn position(&self) -> f64 {
        self.current
    }

    pub fn is_at_bottom(&self) -> bool {
        self.current <= EPSILON && self.target <= EPSILON
    }

    pub fn is_animating(&self) -> bool {
        (self.target - self.current).abs() > EPSILON
    }

    /// A trackpad gesture: the finger has already done the animating.
    pub fn drag(&mut self, delta_lines: f64, max: f64) {
        self.current = (self.current + delta_lines).clamp(0.0, max);
        self.target = self.current;
    }

    /// A wheel notch, or anything else with no motion of its own to follow.
    pub fn glide(&mut self, delta_lines: f64, max: f64) {
        self.target = (self.target + delta_lines).clamp(0.0, max);
    }

    /// Glides to an absolute position — `⌘⇧P`'s "jump to the top", which is a
    /// destination rather than a delta.
    pub fn glide_to(&mut self, lines: f64, max: f64) {
        self.target = lines.clamp(0.0, max);
    }

    pub fn jump_to_bottom(&mut self) {
        self.current = 0.0;
        self.target = 0.0;
    }

    /// Clamps to a history that has shrunk, or grown shorter than where we are.
    pub fn clamp(&mut self, max: f64) {
        self.current = self.current.clamp(0.0, max);
        self.target = self.target.clamp(0.0, max);
    }

    /// Follows a viewport anchored to content that is sliding into history.
    pub fn follow_history(&mut self, lines: f64, max: f64) {
        if self.current <= 0.0 && self.target <= 0.0 {
            return;
        }
        self.current = (self.current + lines).min(max);
        self.target = (self.target + lines).min(max);
    }

    /// Advances toward the target. Returns whether anything moved.
    pub fn advance(&mut self, dt: f64) -> bool {
        let distance = self.target - self.current;
        if distance.abs() <= EPSILON {
            if self.current != self.target {
                self.current = self.target;
                return true;
            }
            return false;
        }
        // Frame-rate independent: the same gesture takes the same time at 60 and 120 Hz.
        self.current += distance * (1.0 - (-dt / TAU).exp());
        if (self.target - self.current).abs() <= EPSILON {
            self.current = self.target;
        }
        true
    }

    /// Splits the current position into whole lines for the model and a pixel shift for
    /// the row buffer.
    ///
    /// The model is asked for `ceil(position)` lines, one more than strictly visible,
    /// and the shift slides that extra line back up off the top edge. Asking for
    /// `floor` instead would leave a gap at the top for every fractional position.
    pub fn placement(&self, cell_h: f64) -> ScrollPlacement {
        let whole = self.current.floor();
        let fraction = self.current - whole;
        if fraction <= EPSILON {
            return ScrollPlacement {
                lines: whole as usize,
                shift: 0.0,
                overscan: false,
            };
        }
        ScrollPlacement {
            lines: whole as usize + 1,
            shift: (fraction - 1.0) * cell_h,
            overscan: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL_H: f64 = 24.0;

    #[test]
    fn a_fresh_viewport_sits_at_the_live_bottom() {
        let s = ScrollAnimator::new();
        assert!(s.is_at_bottom());
        assert!(!s.is_animating());
        assert_eq!(
            s.placement(CELL_H),
            ScrollPlacement {
                lines: 0,
                shift: 0.0,
                overscan: false
            }
        );
    }

    /// The finger has already done the animating. Easing a trackpad would be latency.
    #[test]
    fn a_trackpad_drag_lands_immediately() {
        let mut s = ScrollAnimator::new();
        s.drag(2.5, 100.0);
        assert_eq!(s.position(), 2.5);
        assert!(!s.is_animating(), "a drag must not leave an animation running");
    }

    #[test]
    fn a_wheel_notch_eases_toward_its_target() {
        let mut s = ScrollAnimator::new();
        s.glide(3.0, 100.0);
        assert_eq!(s.position(), 0.0, "nothing moves until time passes");
        assert!(s.is_animating());

        s.advance(1.0 / 60.0);
        let after_one_frame = s.position();
        assert!(
            after_one_frame > 0.0 && after_one_frame < 3.0,
            "one frame should be partway there, got {after_one_frame}"
        );

        for _ in 0..60 {
            s.advance(1.0 / 60.0);
        }
        assert!((s.position() - 3.0).abs() < 0.01, "never arrived");
        assert!(!s.is_animating());
    }

    /// The same gesture must take the same wall-clock time whatever the display does.
    #[test]
    fn the_glide_takes_the_same_time_at_any_refresh_rate() {
        let run = |hz: f64| {
            let mut s = ScrollAnimator::new();
            s.glide(10.0, 100.0);
            let steps = (0.1 * hz).round() as u32;
            for _ in 0..steps {
                s.advance(1.0 / hz);
            }
            s.position()
        };
        let at_60 = run(60.0);
        let at_120 = run(120.0);
        assert!(
            (at_60 - at_120).abs() < 0.05,
            "60 Hz reached {at_60}, 120 Hz reached {at_120}"
        );
    }

    /// A fractional position needs one extra line of content, slid up off the top edge.
    /// Rounding down instead would leave a gap along the top for every position that is
    /// not exactly on a line.
    #[test]
    fn a_fractional_position_asks_for_the_partial_row_above() {
        let mut s = ScrollAnimator::new();
        s.drag(2.25, 100.0);
        let p = s.placement(CELL_H);
        assert_eq!(p.lines, 3, "the partly visible line must be included");
        assert!(p.overscan);
        assert!((p.shift - (-18.0)).abs() < 1e-9, "shift was {}", p.shift);
    }

    /// Crossing a line boundary must not jump: the placement either side of an integer
    /// has to describe the same picture.
    #[test]
    fn the_placement_is_continuous_across_a_line_boundary() {
        let pixels = |position: f64| {
            let mut s = ScrollAnimator::new();
            s.drag(position, 100.0);
            let p = s.placement(CELL_H);
            // Where the top of the first requested line lands on screen.
            p.lines as f64 * CELL_H + p.shift
        };

        let below = pixels(2.0 - 1e-6);
        let at = pixels(2.0);
        let above = pixels(2.0 + 1e-6);
        assert!((below - at).abs() < 1e-3, "{below} vs {at} approaching from below");
        assert!((above - at).abs() < 1e-3, "{above} vs {at} leaving above");
    }

    /// The claim the whole feature rests on: moving within one line is a change to the
    /// row buffer and nothing else. The renderer keys its cheap path off exactly this —
    /// same `lines`, so the same glyphs, drawn a few pixels higher.
    #[test]
    fn moving_within_one_line_never_changes_what_the_model_must_show() {
        let mut s = ScrollAnimator::new();
        s.drag(4.0, 100.0);
        let baseline = s.placement(CELL_H).lines;

        let mut shifts = Vec::new();
        for step in 1..20 {
            s.drag(0.05, 100.0);
            let p = s.placement(CELL_H);
            assert_eq!(
                p.lines,
                baseline + 1,
                "crossed into a model change at step {step}, position {}",
                s.position()
            );
            shifts.push(p.shift);
        }

        // And the shift really is moving, or the picture would not be either.
        assert!(
            shifts.windows(2).all(|w| w[1] > w[0]),
            "the pixel shift did not advance: {shifts:?}"
        );
    }

    #[test]
    fn scrolling_is_clamped_to_the_history_that_exists() {
        let mut s = ScrollAnimator::new();
        s.drag(500.0, 4.0);
        assert_eq!(s.position(), 4.0);

        s.glide(500.0, 4.0);
        for _ in 0..120 {
            s.advance(1.0 / 60.0);
        }
        assert_eq!(s.position(), 4.0);

        s.drag(-500.0, 4.0);
        assert_eq!(s.position(), 0.0);
        assert!(s.is_at_bottom());
    }

    /// Output arriving while the user reads history slides the anchor with it, so the
    /// same content stays under the eye.
    #[test]
    fn a_scrolled_viewport_follows_content_into_history() {
        let mut s = ScrollAnimator::new();
        s.drag(3.0, 100.0);
        s.follow_history(1.0, 100.0);
        assert_eq!(s.position(), 4.0);
    }

    #[test]
    fn a_viewport_at_the_bottom_does_not_follow_history() {
        let mut s = ScrollAnimator::new();
        s.follow_history(1.0, 100.0);
        assert_eq!(s.position(), 0.0, "the live view must stay live");
    }

    #[test]
    fn an_arrived_animation_stops_reporting_movement() {
        let mut s = ScrollAnimator::new();
        s.glide(1.0, 100.0);
        while s.advance(1.0 / 60.0) {}
        assert!(!s.advance(1.0 / 60.0), "a settled scroll must not wake the pacer");
    }
}
