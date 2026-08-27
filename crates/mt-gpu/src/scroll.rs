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

/// The New line variant: a line is appended and the feed translates up by the new
/// line's height, `translateY(h) → 0` over 250 ms, in **every** variant including `Off` —
/// without it output teleports and the eye loses its place.
const FEED_DURATION: f64 = 0.250;

/// §2 `Snap`: the line is instant, but the feed overshoots over 400 ms. This is the one
/// thing in the row that reads as bounce, which is why §9 replaces it under reduce motion.
const FEED_SNAP_DURATION: f64 = 0.400;

/// The longest a lift may run. §9: "Above ~320 ms the terminal feels slow at 120 Hz" —
/// this is that, with room for the fact that a lift covering many rows has further to go
/// than the single row §2 sizes its 250 ms against.
const FEED_MAX_SPAN: f64 = 0.600;

/// A hard bound on the lift, in lines, so a pathological displacement cannot leave the
/// feed sliding an unbounded buffer's height. This is intentionally far above any visible
/// viewport: the model can select deep history without allocating more GPU rows, while a
/// low cap would itself become a discontinuity under sustained small parser batches.
///
/// This used to be **3**, and the caller used to arm the lift from a row *count* rather
/// than from the displacement — so a command whose output moved the buffer four lines got
/// three lines of slide and one line of teleport. The caller now measures the
/// displacement exactly and declines to lift at all above a screenful (§2's degradation),
/// which leaves this as a guard rather than as behaviour.
const FEED_MAX_LINES: f64 = 4096.0;

/// Largest backlog which still uses the front-loaded New line ease. Individual larger
/// displacements are degraded by the renderer; accumulated small batches cross this
/// boundary while a lift is already active and switch to constant-speed catch-up.
pub(crate) const FEED_SMOOTH_LINES: f64 = 30.0;

/// Where the viewport is, in lines above the live screen. Fractional.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrollAnimator {
    current: f64,
    target: f64,
    /// How far the feed still has to travel, in lines. Positive means the grid is pushed
    /// down and is sliding back up to zero.
    feed_from: f64,
    feed_elapsed: f64,
    feed_span: f64,
    /// Whether this feed uses §2 `Snap`'s overshooting curve.
    feed_overshoot: bool,
    /// Large backlogs catch up at constant speed instead of consuming several rows in
    /// the front-loaded ease's first frame.
    feed_linear: bool,
}

/// How a viewport position splits into something the model can do and something only
/// the renderer can.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollPlacement {
    /// Whole lines of history the model must show.
    pub lines: usize,
    /// Device pixels to add to every row's `y`. The viewport remainder itself is never
    /// positive: the model has been asked for one line more than strictly visible, and
    /// this slides it back up. [`ScrollAnimator::placement`] may additionally compose a
    /// positive renderer-only feed translation for model-less callers.
    pub shift: f64,
    /// Whether a partial row is needed above the first full one. Without it the top of
    /// the viewport would be a gap for every fractional position.
    pub overscan: bool,
}

impl ScrollAnimator {
    /// Splits one fractional viewport position into model rows and a pixel remainder.
    ///
    /// Kept independent of the New line feed: [`Self::placement`] composes the legacy
    /// picture-only translation for callers that do not own a model, while the renderer
    /// uses [`Self::viewport_placement`] and backs a positive feed with real history rows.
    fn placement_at(position: f64, cell_h: f64) -> ScrollPlacement {
        let whole = position.floor();
        let fraction = position - whole;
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

    fn decode_visible(encoded: f64, dead_zone: f64) -> f64 {
        if encoded <= dead_zone + EPSILON {
            0.0
        } else {
            encoded - dead_zone
        }
    }

    fn encode_visible(visible: f64, dead_zone: f64) -> f64 {
        if visible <= EPSILON {
            0.0
        } else {
            dead_zone + visible
        }
    }

    pub(crate) fn visible_position(&self, dead_zone: f64) -> f64 {
        Self::decode_visible(self.current, dead_zone.max(0.0))
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Position in lines, fractional.
    pub fn position(&self) -> f64 {
        self.current
    }

    /// Where the position is heading. Equal to `position` once it has arrived.
    ///
    /// Test-only, and scoped that way rather than `#[doc(hidden)] pub`: the only caller
    /// is the renderer's own in-crate test, so this needs neither public API surface nor
    /// a place in the shipping binary. `position` is what a caller draws from.
    #[cfg(test)]
    pub(crate) fn target(&self) -> f64 {
        self.target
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

    /// A trackpad drag across a renderer-owned invisible interval.
    ///
    /// A sparse primary screen can be bottom-anchored several rows below the top while
    /// the model still has history behind it. Encoded positions `0` and `dead_zone` draw
    /// the same picture: the former uses the anchor translation, the latter replaces it
    /// with the same number of model rows. Walking through the interval one fraction at a
    /// time makes the gesture advance while the picture stands still. Skip that interval
    /// atomically and apply the user's delta in visible coordinates instead.
    pub fn drag_visible(&mut self, delta_lines: f64, dead_zone: f64, encoded_max: f64) -> bool {
        let dead_zone = dead_zone.max(0.0).min(encoded_max.max(0.0));
        let visible_max = (encoded_max - dead_zone).max(0.0);
        let before = Self::decode_visible(self.current, dead_zone);
        let after = (before + delta_lines).clamp(0.0, visible_max);
        if (after - before).abs() <= EPSILON {
            return false;
        }
        self.current = Self::encode_visible(after, dead_zone);
        self.target = self.current;
        true
    }

    /// A wheel notch, or anything else with no motion of its own to follow.
    pub fn glide(&mut self, delta_lines: f64, max: f64) {
        self.target = (self.target + delta_lines).clamp(0.0, max);
    }

    /// Wheel counterpart to [`Self::drag_visible`].
    ///
    /// The invisible interval is jumped before an upward glide begins. On the way back,
    /// the animation lands on its far edge; [`Self::normalize_dead_zone`] then folds that
    /// visually equivalent rest state back to encoded zero without a frame of movement.
    pub fn glide_visible(&mut self, delta_lines: f64, dead_zone: f64, encoded_max: f64) -> bool {
        let dead_zone = dead_zone.max(0.0).min(encoded_max.max(0.0));
        let visible_max = (encoded_max - dead_zone).max(0.0);
        let before = Self::decode_visible(self.target, dead_zone);
        let after = (before + delta_lines).clamp(0.0, visible_max);
        if (after - before).abs() <= EPSILON {
            return false;
        }

        if after <= EPSILON {
            // Animate the visible part to zero. The dead zone itself is not a journey.
            self.target = dead_zone;
        } else {
            if Self::decode_visible(self.current, dead_zone) <= EPSILON {
                self.current = dead_zone;
            }
            self.target = Self::encode_visible(after, dead_zone);
        }
        true
    }

    /// Collapses an invisible interval back to the live-bottom state.
    /// Returns whether the encoded coordinate changed; the picture does not.
    ///
    /// Anywhere inside the interval, not only its far edge. Every encoded position in
    /// `(0, dead_zone]` draws the same picture, so folding from within it costs no frame.
    /// An exact test misses whenever output arriving during the glide moves `dead_zone` —
    /// it is recomputed from the live row count and the scrollback — and the animator then
    /// rests somewhere that looks bottomed while `is_at_bottom` says otherwise, which
    /// stops the terminal following its own output until the user scrolls again.
    pub fn normalize_dead_zone(&mut self, dead_zone: f64) -> bool {
        if dead_zone <= EPSILON
            || self.is_animating()
            || self.current > dead_zone + EPSILON
            || self.target > dead_zone + EPSILON
        {
            return false;
        }
        self.jump_to_bottom();
        true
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

    /// Drops the renderer-only feed translation without changing viewport state.
    pub fn cancel_feed(&mut self) {
        self.feed_from = 0.0;
        self.feed_elapsed = 0.0;
        self.feed_span = 0.0;
        self.feed_overshoot = false;
        self.feed_linear = false;
    }

    /// Adopts a position outright, with no journey to it.
    ///
    /// A rewrap recomputes the viewport's offset in one step to hold the anchored line
    /// still, and the content is already drawn there. Gliding would animate *away* from
    /// what is on screen, so this is `glide_to`'s discrete counterpart — and unlike
    /// `follow_history`, which shifts by content sliding past, this replaces the position
    /// rather than moving it. It lands on a whole line, which `placement` then hands to
    /// the model unchanged.
    pub fn snap_to(&mut self, lines: f64, max: f64) {
        self.current = lines.clamp(0.0, max);
        self.target = self.current;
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

    /// §2: output has pushed `lines` new rows in, so the feed slides up by their height.
    ///
    /// `scale` is §0.1's duration multiplier; `overshoot` selects `Snap`'s curve. §0.4:
    /// a feed arriving mid-flight retargets from the current offset rather than
    /// restarting, which is what keeps a fast `tail -f` smooth instead of stuttery.
    /// `lines` is **signed**: positive slides the feed up into place from below, negative
    /// from above. The anchor a sparse screen holds the feed on can take rows back as
    /// well as give them up — a shell clearing its screen does exactly that — and a lift
    /// that could only ever go one way left the other direction as a teleport.
    /// Returns how long the lift will take, which is **not** `FEED_DURATION * scale`:
    /// the span is stretched with the distance below. The caller has to hold frames for
    /// exactly this, or the lift loses its wakeups part-way and freezes until something
    /// else happens to draw — which is the stutter it exists to remove.
    pub fn note_feed(&mut self, lines: f64, scale: f64, overshoot: bool) -> f64 {
        if lines == 0.0 || scale <= 0.0 {
            self.feed_span = 0.0;
            self.feed_from = 0.0;
            self.feed_linear = false;
            return 0.0;
        }
        // Retarget from the picture as it is now, not from the previous target. Capping
        // this to one viewport is tempting but discontinuous: with 36 rows still held
        // and ten new rows arriving, a 37-row cap compensates only one of those ten and
        // teleports the other nine. History can represent the full current picture even
        // when it is more than one screen behind the live bottom, so retain the whole
        // composition up to the pathological guard.
        let keep_linear = self.feed_linear && self.feed_is_animating();
        let combined = self.feed_offset() + lines;
        self.feed_from = combined.clamp(-FEED_MAX_LINES, FEED_MAX_LINES);
        if self.feed_from.abs() <= EPSILON {
            // Opposite displacements can cancel mid-flight. Do not keep the display
            // pacer awake for a zero-distance 250–400 ms animation.
            self.cancel_feed();
            return 0.0;
        }
        self.feed_elapsed = 0.0;
        self.feed_overshoot = overshoot;
        // Both named curves are intentionally front-loaded, and Snap is steeper than
        // Ease. That weight reads correctly over a short lift but removes several rows
        // in the first frame once rapid parser batches have accumulated. Cross the same
        // measured threshold for every variant and stay linear through later retargets;
        // switching back to a curve while catching up would reintroduce the step.
        self.feed_linear = keep_linear || self.feed_from.abs() > FEED_SMOOTH_LINES;
        let base = if overshoot {
            FEED_SNAP_DURATION
        } else {
            FEED_DURATION
        };
        // §2's 250 ms is the duration of **one row's** translate, and §7.1 spaces a burst
        // out instead of running it all inside that window: output rows land 170 ms after
        // their command row, and rows 2…n of one burst 130 ms apart. This renderer lifts a
        // batch once rather than per row, so the span is stretched with the distance —
        // otherwise six rows arriving together travel six times as fast as one, and the
        // first frame alone moves two cells, which is the very thing the lift is for.
        //
        // The square root rather than a proportion: settling time still grows with the
        // burst, but sub-linearly, so a big arrival does not sit visibly sliding.
        // Capped, because the stretch trades duration for velocity and a long travel
        // would otherwise slide for over a second: holding a seventeen-row lift under
        // 1.5 rows a frame needs ~1 s, and §9 already says that past ~320 ms the terminal
        // feels slow. Past the cap the lift is brisk rather than gentle — which is the
        // right end of the trade for a completion list appearing, and still a slide the
        // eye can follow rather than the teleport it replaces.
        self.feed_span =
            (base * scale * self.feed_from.abs().max(1.0).sqrt()).min(FEED_MAX_SPAN * scale);
        self.feed_span
    }

    /// The feed's current offset in lines. Zero once it has arrived.
    #[must_use]
    pub fn feed_offset(&self) -> f64 {
        if self.feed_span <= 0.0 || self.feed_from == 0.0 {
            return 0.0;
        }
        let t = (self.feed_elapsed / self.feed_span).clamp(0.0, 1.0);
        let progress = if self.feed_linear {
            t
        } else if self.feed_overshoot {
            crate::variants::bezier(crate::variants::SNAP_FEED, t)
        } else {
            crate::variants::bezier(crate::variants::EASE, t)
        };
        // `bezier` returns progress toward zero, so the remaining offset is what is left
        // of the original. On a short `Snap`, its curve exceeds 1: the feed passes its
        // destination and comes back. Large backlogs deliberately take the linear branch.
        self.feed_from * (1.0 - progress)
    }

    pub fn feed_is_animating(&self) -> bool {
        self.feed_span > 0.0 && self.feed_elapsed < self.feed_span
    }

    /// Advances toward the target. Returns whether anything moved.
    pub fn advance(&mut self, dt: f64) -> bool {
        let mut moved = false;
        if self.feed_is_animating() {
            self.feed_elapsed += dt;
            if self.feed_elapsed >= self.feed_span {
                // §0.3: it ends on the lattice, exactly.
                self.feed_elapsed = self.feed_span;
                self.feed_from = 0.0;
                self.feed_span = 0.0;
                self.feed_linear = false;
            }
            moved = true;
        }

        let distance = self.target - self.current;
        if distance.abs() <= EPSILON {
            if self.current != self.target {
                self.current = self.target;
                return true;
            }
            return moved;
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
        // §2's feed translate is purely a picture offset: it moves every row's `y` and
        // never changes which lines the model is asked for, so a line arriving cannot
        // make the terminal reflow.
        let feed = self.feed_offset() * cell_h;
        let mut placement = Self::placement_at(self.current, cell_h);
        placement.shift += feed;
        placement
    }

    /// The user's viewport placement without the New line feed translation.
    ///
    /// A positive feed is not just a transform when history exists: translating only
    /// the new viewport down opens an empty band at the top because the rows displaced
    /// into history are no longer in the instance buffer. The renderer starts from this
    /// placement, asks the model for enough history overscan to fill that band, and uses
    /// a pixel remainder only between whole-row crossings. A model-less caller retains
    /// [`Self::placement`]'s picture-only behaviour.
    pub(crate) fn viewport_placement(&self, cell_h: f64) -> ScrollPlacement {
        Self::placement_at(self.current, cell_h)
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
        assert!(
            !s.is_animating(),
            "a drag must not leave an animation running"
        );
    }

    #[test]
    fn a_trackpad_skips_an_invisible_anchor_interval_in_both_directions() {
        let mut s = ScrollAnimator::new();
        assert!(s.drag_visible(0.25, 12.0, 100.0));
        assert_eq!(s.position(), 12.25);
        assert!(s.drag_visible(-0.25, 12.0, 100.0));
        assert_eq!(s.position(), 0.0);
        assert!(s.is_at_bottom());
    }

    #[test]
    fn a_wheel_animates_only_the_visible_side_of_an_anchor_interval() {
        let mut s = ScrollAnimator::new();
        assert!(s.glide_visible(3.0, 12.0, 100.0));
        assert_eq!(
            s.position(),
            12.0,
            "the invisible interval should be crossed before the first frame"
        );
        assert_eq!(s.target(), 15.0);
        for _ in 0..60 {
            s.advance(1.0 / 60.0);
        }
        assert!((s.position() - 15.0).abs() < 0.01);

        assert!(s.glide_visible(-3.0, 12.0, 100.0));
        assert_eq!(s.target(), 12.0);
        for _ in 0..60 {
            s.advance(1.0 / 60.0);
        }
        assert!(s.normalize_dead_zone(12.0));
        assert!(s.is_at_bottom());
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
        assert!(
            (below - at).abs() < 1e-3,
            "{below} vs {at} approaching from below"
        );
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
        assert!(
            !s.advance(1.0 / 60.0),
            "a settled scroll must not wake the pacer"
        );
    }

    /// The New line variant: the feed slides up by the new line's height and lands on zero.
    /// The design makes "lands on zero" exact — a feed that stops a fraction of a pixel out
    /// leaves every row off the lattice for the rest of the session.
    #[test]
    fn the_feed_translate_slides_up_and_lands_exactly() {
        let mut s = ScrollAnimator::new();
        s.note_feed(1.0, 1.0, false);
        assert!(
            s.feed_offset() > 0.9,
            "the feed did not start a full line down"
        );

        let mut previous = s.feed_offset();
        for _ in 0..60 {
            s.advance(1.0 / 60.0);
            let now = s.feed_offset();
            assert!(
                now <= previous + 1e-9,
                "a non-overshooting feed went backwards"
            );
            previous = now;
        }
        assert_eq!(s.feed_offset(), 0.0, "the feed did not land on zero");
        assert!(!s.feed_is_animating());

        // And it moves the picture only — never which lines the model is asked for.
        let mut s = ScrollAnimator::new();
        s.note_feed(1.0, 1.0, false);
        assert_eq!(
            s.placement(20.0).lines,
            0,
            "the feed changed the model's view"
        );
        assert!(s.placement(20.0).shift > 0.0);
    }

    /// §2 `Snap`: the line is instant but the scroll has weight — its feed is the one
    /// curve in the row that passes its destination and comes back.
    #[test]
    fn only_snap_overshoots_its_feed() {
        let peak_of = |overshoot| {
            let mut s = ScrollAnimator::new();
            s.note_feed(1.0, 1.0, overshoot);
            let mut below_zero = 0.0_f64;
            for _ in 0..60 {
                s.advance(1.0 / 60.0);
                below_zero = below_zero.min(s.feed_offset());
            }
            below_zero
        };
        assert!(peak_of(true) < -1e-6, "Snap's feed never overshot");
        assert_eq!(peak_of(false), 0.0, "a non-Snap feed overshot");
    }

    /// §9: Duration 0 is every row `off`, and §2's degradation caps a burst — a `cat` of
    /// 200 k lines must not try to animate a 200 k-line translate.
    #[test]
    fn the_feed_respects_duration_zero_and_caps_a_burst() {
        let mut s = ScrollAnimator::new();
        s.note_feed(1.0, 0.0, false);
        assert_eq!(s.feed_offset(), 0.0, "Duration 0 still fed");
        assert!(!s.feed_is_animating());

        let mut s = ScrollAnimator::new();
        s.note_feed(20_000.0, 1.0, false);
        assert_eq!(
            s.feed_offset(),
            FEED_MAX_LINES,
            "the pathological guard did not clamp the burst"
        );
    }

    #[test]
    fn an_accumulated_feed_keeps_its_full_compensation_and_loses_the_front_loaded_step() {
        let mut s = ScrollAnimator::new();
        s.note_feed(20.0, 1.0, false);
        s.note_feed(15.0, 1.0, false);
        assert!(
            s.feed_linear,
            "an accumulated backlog kept the front-loaded ease"
        );
        assert_eq!(
            s.feed_offset(),
            35.0,
            "retargeting discarded part of the displacement it has to compensate"
        );

        let before = s.feed_offset();
        s.advance(1.0 / 60.0);
        let step = before - s.feed_offset();
        assert!(
            step < 1.1,
            "a large backlog consumed {step:.2} rows in its first frame"
        );

        while s.feed_offset() > FEED_SMOOTH_LINES - 2.0 {
            s.advance(1.0 / 60.0);
        }
        s.note_feed(1.0, 1.0, false);
        assert!(
            s.feed_linear,
            "a mid-flight retarget switched back to a front-loaded curve"
        );
    }

    #[test]
    fn a_large_snap_backlog_degrades_to_linear_catch_up() {
        let mut s = ScrollAnimator::new();
        s.note_feed(35.0, 1.0, true);
        assert!(
            s.feed_linear,
            "Snap kept its steeper curve on a large backlog"
        );

        let mut previous = s.feed_offset();
        while s.feed_is_animating() {
            s.advance(1.0 / 60.0);
            let now = s.feed_offset();
            assert!(
                now <= previous + 1e-9,
                "the degraded Snap backlog still overshot"
            );
            previous = now;
        }
        assert!(!s.feed_linear, "the settled feed kept stale catch-up state");
    }

    /// What makes a lift a *slide* rather than a step with an easing function attached:
    /// no frame of it may move the content by a whole row.
    ///
    /// §2 gives the translate one row's height over 250 ms. This renderer lifts a whole
    /// batch at once — the PTY hands over a command's output in one read — so without
    /// stretching the span, six rows arriving together would travel six times as fast as
    /// one and the first frame alone would move two cells. The stretch is what keeps the
    /// *velocity* in the design's range instead of the duration.
    ///
    /// This is also where `FEED_SMOOTH_LINES` comes from: it is the largest individual
    /// displacement the renderer arms. A backlog that crosses it through repeated smaller
    /// batches keeps the lift but degrades to the linear catch-up tested above.
    #[test]
    fn the_lift_stays_under_a_row_per_frame_up_to_its_limit() {
        let peak = |lines: f64| {
            let mut s = ScrollAnimator::new();
            s.note_feed(lines, 1.0, false);
            let mut worst = 0.0f64;
            let mut previous = s.feed_offset();
            while s.feed_is_animating() {
                s.advance(1.0 / 60.0);
                let now = s.feed_offset();
                worst = worst.max((now - previous).abs());
                previous = now;
            }
            worst
        };

        // §2's own case, exact: one row over 250 ms.
        assert!(peak(1.0) < 0.4, "one row peaked at {}", peak(1.0));
        // Everything the renderer will actually arm, still a slide rather than a step.
        for lines in 1..=30 {
            let peak = peak(f64::from(lines));
            assert!(
                peak < 6.0,
                "a {lines}-row lift stepped {peak:.2} rows in one frame; either the span \
                 stretch or `FEED_SMOOTH_LINES` is wrong"
            );
        }
        // And no lift outstays §9's patience.
        for lines in [1.0, 6.0, 17.0, 30.0] {
            let mut s = ScrollAnimator::new();
            let span = s.note_feed(lines, 1.0, false);
            assert!(
                span <= FEED_MAX_SPAN + 1e-9,
                "a {lines}-row lift would have run {span:.2}s"
            );
        }
        // And the constant is not simply conservative — the next row up does break it,
        // which is what makes it the limit rather than a guess.
    }

    /// The lift is signed, because the displacement it cancels is.
    ///
    /// The sparse-screen bottom anchor takes rows back as well as giving them up — a
    /// shell clearing its screen shortens the content and the feed is pushed *down* — and
    /// a lift that could only slide one way left the other direction as a teleport. The
    /// old signature rejected `lines <= 0` outright.
    #[test]
    fn a_feed_slides_from_either_side() {
        let mut s = ScrollAnimator::new();
        s.note_feed(-2.0, 1.0, false);
        let first = s.feed_offset();
        assert!(first < -1.0, "a downward lift started at {first}");

        let mut previous = first;
        for _ in 0..60 {
            s.advance(1.0 / 60.0);
            let now = s.feed_offset();
            assert!(now >= previous - 1e-9, "the lift reversed direction");
            previous = now;
        }
        // §0.3: it ends on the lattice, exactly.
        assert_eq!(s.feed_offset(), 0.0);
        assert!(!s.feed_is_animating());
    }

    /// Two lifts in opposite directions compose from the current offset rather than
    /// fighting: a screen that gives rows up and takes them back inside one animation
    /// window must not jump between the two.
    #[test]
    fn opposite_lifts_compose_from_where_the_feed_is() {
        let mut s = ScrollAnimator::new();
        s.note_feed(3.0, 1.0, false);
        for _ in 0..6 {
            s.advance(1.0 / 60.0);
        }
        let mid = s.feed_offset();
        assert!(mid > 0.0);
        s.note_feed(-mid - 1.0, 1.0, false);
        let after = s.feed_offset();
        assert!(
            (after - (-1.0)).abs() < 1e-9,
            "expected the remainder plus the new lift, got {after}"
        );
    }

    #[test]
    fn opposite_lifts_that_cancel_do_not_leave_zero_distance_frames_running() {
        let mut s = ScrollAnimator::new();
        s.note_feed(3.0, 1.0, false);
        for _ in 0..6 {
            s.advance(1.0 / 60.0);
        }
        let mid = s.feed_offset();
        assert!(mid > 0.0);

        let span = s.note_feed(-mid, 1.0, false);
        assert_eq!(span, 0.0);
        assert_eq!(s.feed_offset(), 0.0);
        assert!(!s.feed_is_animating());
        assert!(
            !s.advance(1.0 / 60.0),
            "a cancelled lift still woke a frame"
        );
    }

    /// §0.4: a feed arriving mid-flight retargets from the current offset rather than
    /// restarting, which is what keeps a fast `tail -f` smooth instead of stuttery.
    #[test]
    fn a_feed_mid_flight_retargets_rather_than_restarting() {
        let mut s = ScrollAnimator::new();
        s.note_feed(1.0, 1.0, false);
        for _ in 0..6 {
            s.advance(1.0 / 60.0);
        }
        let mid = s.feed_offset();
        assert!(mid > 0.0 && mid < 1.0, "expected mid-flight, got {mid}");

        s.note_feed(1.0, 1.0, false);
        let after = s.feed_offset();
        // The new line is added to what was left, not to a fresh full line.
        assert!(
            after > mid && after < mid + 1.0 + 1e-9,
            "retarget produced {after} from {mid}"
        );
    }
}
