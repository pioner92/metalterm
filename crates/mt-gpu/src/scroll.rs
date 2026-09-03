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
//!
//! AppKit's precise-scroll events are not guaranteed to arrive at the display cadence.
//! In particular, a 60 Hz event stream shown on a 120 Hz panel otherwise changes only
//! every second frame. [`PreciseScrollResampler`] linearly fills those display samples
//! without inventing distance or easing past the latest position reported by the device.

use std::collections::VecDeque;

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

/// Initial duration represented by one AppKit precise-scroll sample.
///
/// A 60 Hz default makes the first sample of a gesture occupy two 120 Hz frames and one
/// 60 Hz frame. As soon as a second sample arrives its timestamp replaces this estimate.
const PRECISE_SAMPLE_SECONDS: f64 = 1.0 / 60.0;

/// Treat a later sample as a new gesture even when AppKit supplied no phase markers.
/// Magic Mouse events commonly have phase `None`; the gap is their only boundary.
const PRECISE_RESET_GAP: f64 = 0.100;

/// Plausible bounds for event coalescing. They prevent duplicate timestamps or a paused
/// main thread from turning one sample into either an impulse or a many-frame crawl.
const PRECISE_MIN_SAMPLE_SECONDS: f64 = 1.0 / 240.0;
const PRECISE_MAX_SAMPLE_SECONDS: f64 = 1.0 / 30.0;
const PRECISE_TIME_EPSILON: f64 = 1e-9;

/// Most of a boundary-crossing precise step is still the finger's movement and must be
/// shown in that frame. Retaining one final row gives the stop enough visible distance to
/// decelerate; retaining the whole reachable distance made a fast crossing crawl through
/// many rows after the fingers had already finished.
const PRECISE_BOTTOM_SETTLE_MAX_LINES: f64 = 1.0;

/// A tiny remainder should not occupy the full Motion duration while moving less than a
/// pixel. Scale with the square root of distance, but retain a short quarter-duration
/// floor so the last visible pixels do not become a cut.
const PRECISE_BOTTOM_SETTLE_MIN_SPAN_FRACTION: f64 = 0.25;

/// Converts irregular precise-scroll input samples into one bounded delta per display
/// frame. It is deliberately not an animator: it never extrapolates beyond input already
/// received, and draining it always sums to the exact reported distance.
#[derive(Debug, Clone, Copy)]
struct PreciseScrollSegment {
    remaining_lines: f64,
    remaining_seconds: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct PreciseScrollResampler {
    segments: VecDeque<PreciseScrollSegment>,
    last_event_at: Option<f64>,
    urgent_lines: f64,
}

impl Default for PreciseScrollResampler {
    fn default() -> Self {
        Self {
            // Normal operation keeps at most one input interval queued. Reserve a few
            // slots up front so the event and frame paths never allocate in that case.
            segments: VecDeque::with_capacity(8),
            last_event_at: None,
            urgent_lines: 0.0,
        }
    }
}

impl PreciseScrollResampler {
    pub(crate) fn begin(&mut self) {
        self.last_event_at = None;
        self.finish_queued_on_next_frame();
    }

    pub(crate) fn push(&mut self, delta_lines: f64, event_at: f64) {
        if !delta_lines.is_finite() || delta_lines.abs() <= f64::EPSILON {
            return;
        }

        let elapsed = self.last_event_at.map(|previous| event_at - previous);
        let continues_gesture = elapsed.is_some_and(|elapsed| {
            elapsed.is_finite() && elapsed > 0.0 && elapsed <= PRECISE_RESET_GAP
        });
        if elapsed.is_some_and(|elapsed| elapsed.is_finite() && elapsed > PRECISE_RESET_GAP) {
            self.finish_queued_on_next_frame();
        }
        let sample_seconds = elapsed
            .filter(|_| continues_gesture)
            .map_or(PRECISE_SAMPLE_SECONDS, |elapsed| {
                elapsed.clamp(PRECISE_MIN_SAMPLE_SECONDS, PRECISE_MAX_SAMPLE_SECONDS)
            });
        // Keep each timestamp interval separate. In particular, never apply the newest
        // (and during momentum, progressively slower) rate to distance left from an
        // older sample: doing so turns one frame of interpolation latency into a visible
        // one-to-two-second crawl after the fingers have stopped.
        self.push_segment(delta_lines, sample_seconds);
        self.last_event_at = Some(event_at);
    }

    fn push_segment(&mut self, mut lines: f64, mut seconds: f64) {
        // Unshown movement in the old direction is not a position the display has to
        // visit after the finger has already reversed. Net it against the newest sample,
        // retaining each side's original rate for whatever distance survives.
        if self.urgent_lines != 0.0 && self.urgent_lines.signum() != lines.signum() {
            let urgent_abs = self.urgent_lines.abs();
            let incoming_abs = lines.abs();
            if urgent_abs <= incoming_abs {
                let surviving_fraction = (incoming_abs - urgent_abs) / incoming_abs;
                lines += self.urgent_lines;
                seconds *= surviving_fraction;
                self.urgent_lines = 0.0;
            } else {
                self.urgent_lines += lines;
                return;
            }
            if lines.abs() <= f64::EPSILON {
                return;
            }
        }

        while let Some(previous) = self.segments.back_mut() {
            if previous.remaining_lines.signum() == lines.signum() {
                break;
            }

            let previous_abs = previous.remaining_lines.abs();
            let incoming_abs = lines.abs();
            if previous_abs <= incoming_abs {
                let surviving_fraction = (incoming_abs - previous_abs) / incoming_abs;
                lines += previous.remaining_lines;
                seconds *= surviving_fraction;
                self.segments.pop_back();
            } else {
                let surviving_fraction = (previous_abs - incoming_abs) / previous_abs;
                previous.remaining_lines += lines;
                previous.remaining_seconds *= surviving_fraction;
                return;
            }

            if lines.abs() <= f64::EPSILON {
                return;
            }
        }

        self.segments.push_back(PreciseScrollSegment {
            remaining_lines: lines,
            remaining_seconds: seconds,
        });
    }

    pub(crate) fn end(&mut self) {
        // Keep the exact final distance, but finish it on the next display frame. With
        // normal delivery this is at most one input interval; the explicit flush also
        // prevents a stalled main thread from replaying old momentum after the gesture.
        self.last_event_at = None;
        self.finish_queued_on_next_frame();
    }

    fn finish_queued_on_next_frame(&mut self) {
        self.urgent_lines += self
            .segments
            .drain(..)
            .map(|segment| segment.remaining_lines)
            .sum::<f64>();
        if self.urgent_lines.abs() <= f64::EPSILON {
            self.urgent_lines = 0.0;
        }
    }

    pub(crate) fn cancel(&mut self) {
        // Retain the small startup allocation: ordinary wheel input and boundary hits
        // cancel this path, and neither should allocate on the next trackpad gesture.
        self.segments.clear();
        self.last_event_at = None;
        self.urgent_lines = 0.0;
    }

    /// Takes every accepted sample that has not reached the display yet.
    ///
    /// Used only when scroll smoothing is switched off live. Draining retains the
    /// queue's capacity, so toggling the setting cannot make the next gesture allocate.
    pub(crate) fn take_pending(&mut self) -> f64 {
        self.finish_queued_on_next_frame();
        let pending = self.urgent_lines;
        self.last_event_at = None;
        self.urgent_lines = 0.0;
        pending
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.urgent_lines != 0.0 || !self.segments.is_empty()
    }

    /// Returns this display frame's part of the latest received input position.
    pub(crate) fn advance(&mut self, frame_dt: f64) -> f64 {
        if !self.is_pending() || !frame_dt.is_finite() || frame_dt <= 0.0 {
            return 0.0;
        }

        if self.urgent_lines != 0.0 {
            let displayed = self.urgent_lines;
            self.urgent_lines = 0.0;
            return displayed;
        }

        let mut frame_left = frame_dt;
        let mut displayed = 0.0;
        while frame_left > PRECISE_TIME_EPSILON {
            let Some(segment) = self.segments.front_mut() else {
                break;
            };
            if segment.remaining_seconds <= frame_left + PRECISE_TIME_EPSILON {
                displayed += segment.remaining_lines;
                frame_left = (frame_left - segment.remaining_seconds).max(0.0);
                self.segments.pop_front();
            } else {
                let fraction = frame_left / segment.remaining_seconds;
                let step = segment.remaining_lines * fraction;
                displayed += step;
                segment.remaining_lines -= step;
                segment.remaining_seconds -= frame_left;
                frame_left = 0.0;
            }
        }
        displayed
    }
}

/// Lift Smooth: a line is appended and the feed translates up by the new line's height,
/// `translateY(h) → 0` over 250 ms. This is byte-for-byte the original feed timing.
const FEED_DURATION: f64 = 0.250;

/// Lift Spring: the exact duration previously shipped for the feed's Snap motion.
const FEED_SPRING_DURATION: f64 = 0.400;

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

/// Largest backlog which still uses the front-loaded Lift ease. Individual larger
/// displacements are degraded by the renderer; accumulated small batches cross this
/// boundary while a lift is already active and switch to constant-speed catch-up.
pub(crate) const FEED_SMOOTH_LINES: f64 = 30.0;

/// Where the viewport is, in lines above the live screen. Fractional.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrollAnimator {
    current: f64,
    target: f64,
    /// A trackpad crossing the live-bottom edge gets one explicit, bounded exit. Unlike
    /// the ordinary wheel's exponential approach, this has a fixed deadline: the Motion
    /// duration can make the stop easy to inspect without recreating an invisible tail.
    bottom_settle_from: f64,
    bottom_settle_elapsed: f64,
    bottom_settle_span: f64,
    /// How far the feed still has to travel, in lines. Positive means the grid is pushed
    /// down and is sliding back up to zero.
    feed_from: f64,
    feed_elapsed: f64,
    feed_span: f64,
    /// Whether this feed uses Lift `Spring`'s overshooting curve.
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
    /// Kept independent of Lift: [`Self::placement`] composes the legacy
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
        if encoded <= dead_zone {
            0.0
        } else {
            encoded - dead_zone
        }
    }

    fn encode_visible(visible: f64, dead_zone: f64) -> f64 {
        if visible <= 0.0 {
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
        !self.bottom_settle_is_active() && self.current <= EPSILON && self.target <= EPSILON
    }

    pub fn is_animating(&self) -> bool {
        self.bottom_settle_is_active() || (self.target - self.current).abs() > EPSILON
    }

    fn bottom_settle_is_active(&self) -> bool {
        self.bottom_settle_span > 0.0
            && self.bottom_settle_elapsed + PRECISE_TIME_EPSILON < self.bottom_settle_span
    }

    fn cancel_bottom_settle(&mut self) {
        self.bottom_settle_from = 0.0;
        self.bottom_settle_elapsed = 0.0;
        self.bottom_settle_span = 0.0;
    }

    /// A trackpad gesture: the finger has already done the animating.
    pub fn drag(&mut self, delta_lines: f64, max: f64) {
        self.cancel_bottom_settle();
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
        // Physical input can legitimately be smaller than the animator's visual
        // completion epsilon, especially after a 120 Hz frame splits a slow sample.
        // Keep it in the fractional position so repeated micro-deltas accumulate.
        if after == before {
            return false;
        }
        self.cancel_bottom_settle();
        self.current = Self::encode_visible(after, dead_zone);
        self.target = self.current;
        true
    }

    /// Converts a precise-scroll step that would cross the live bottom into a short
    /// monotonic settle. The finger path remains exact everywhere else; only the
    /// unreachable part beyond zero is replaced by the same frame-clocked decay an
    /// ordinary wheel uses.
    pub(crate) fn settle_precise_bottom_crossing(
        &mut self,
        delta_lines: f64,
        dead_zone: f64,
        duration: f64,
    ) -> bool {
        if delta_lines >= 0.0 || !duration.is_finite() || duration <= 0.0 {
            return false;
        }
        let dead_zone = dead_zone.max(0.0);
        let visible = Self::decode_visible(self.current, dead_zone);
        if visible <= EPSILON || visible + delta_lines > 0.0 {
            return false;
        }

        // Apply the reachable part of a large physical step immediately and retain only
        // the final row for the settle. Keeping all of `visible` here made a fast crossing
        // from many rows away crawl to the edge long after the input had ended.
        let settle_visible = visible.min(PRECISE_BOTTOM_SETTLE_MAX_LINES);
        self.current = Self::encode_visible(settle_visible, dead_zone);
        self.target = dead_zone;
        self.bottom_settle_from = self.current;
        self.bottom_settle_elapsed = 0.0;
        let distance_fraction = (settle_visible / PRECISE_BOTTOM_SETTLE_MAX_LINES)
            .sqrt()
            .clamp(PRECISE_BOTTOM_SETTLE_MIN_SPAN_FRACTION, 1.0);
        self.bottom_settle_span = duration * distance_fraction;
        true
    }

    pub(crate) fn is_settling_to_visible_bottom(&self, dead_zone: f64) -> bool {
        let dead_zone = dead_zone.max(0.0);
        self.bottom_settle_is_active() && Self::decode_visible(self.target, dead_zone) <= EPSILON
    }

    /// A wheel notch, or anything else with no motion of its own to follow.
    pub fn glide(&mut self, delta_lines: f64, max: f64) {
        self.cancel_bottom_settle();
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
        self.cancel_bottom_settle();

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
            || self.current > dead_zone
            || self.target > dead_zone
        {
            return false;
        }
        self.jump_to_bottom();
        true
    }

    /// Glides to an absolute position — `⌘⇧P`'s "jump to the top", which is a
    /// destination rather than a delta.
    pub fn glide_to(&mut self, lines: f64, max: f64) {
        // An absolute destination supersedes the boundary exit that was running before
        // it. Retaining that exit would combine its old origin and elapsed time with the
        // new target on the next frame, which can turn a Find/Scroll-to-top command into
        // a discontinuous jump through history.
        self.cancel_bottom_settle();
        self.target = lines.clamp(0.0, max);
    }

    /// Lands an active precise-scroll boundary exit at its already chosen destination.
    /// Used when motion is disabled while the exit is in flight.
    pub(crate) fn finish_bottom_settle(&mut self) -> bool {
        if !self.bottom_settle_is_active() {
            return false;
        }
        self.current = self.target;
        self.cancel_bottom_settle();
        true
    }

    /// Lands only the user-owned viewport journey, leaving output Lift untouched.
    ///
    /// This is the transition from smooth to direct scrolling: distance already accepted
    /// from a wheel or precise device must not disappear merely because the setting was
    /// changed while it was still in flight.
    pub(crate) fn finish_viewport_motion(&mut self) -> bool {
        let moved = self.current != self.target || self.bottom_settle_is_active();
        self.current = self.target;
        self.cancel_bottom_settle();
        moved
    }

    pub fn jump_to_bottom(&mut self) {
        self.cancel_bottom_settle();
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
        self.cancel_bottom_settle();
        self.current = lines.clamp(0.0, max);
        self.target = self.current;
    }

    /// Clamps to a history that has shrunk, or grown shorter than where we are.
    pub fn clamp(&mut self, max: f64) {
        self.cancel_bottom_settle();
        self.current = self.current.clamp(0.0, max);
        self.target = self.target.clamp(0.0, max);
    }

    /// Follows a viewport anchored to content that is sliding into history.
    pub fn follow_history(&mut self, lines: f64, max: f64) {
        if self.current <= 0.0 && self.target <= 0.0 {
            return;
        }
        self.cancel_bottom_settle();
        self.current = (self.current + lines).min(max);
        self.target = (self.target + lines).min(max);
    }

    /// §2: output has pushed `lines` new rows in, so the feed slides up by their height.
    ///
    /// `scale` is §0.1's duration multiplier; `spring` selects Spring's curve. §0.4:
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
    pub fn note_feed(&mut self, lines: f64, scale: f64, spring: bool) -> f64 {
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
        self.feed_overshoot = spring;
        // Both named curves are intentionally front-loaded, and Spring is steeper than
        // Ease. That weight reads correctly over a short lift but removes several rows
        // in the first frame once rapid parser batches have accumulated. Cross the same
        // measured threshold for every variant and stay linear through later retargets;
        // switching back to a curve while catching up would reintroduce the step.
        self.feed_linear = keep_linear || self.feed_from.abs() > FEED_SMOOTH_LINES;
        let base = if spring {
            FEED_SPRING_DURATION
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
            crate::variants::bezier(crate::variants::SPRING_FEED, t)
        } else {
            crate::variants::bezier(crate::variants::EASE, t)
        };
        // `bezier` returns progress toward zero, so the remaining offset is what is left
        // of the original. On a short Spring, its curve exceeds 1: the feed passes its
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

        if self.bottom_settle_is_active() {
            self.bottom_settle_elapsed =
                (self.bottom_settle_elapsed + dt).min(self.bottom_settle_span);
            let t = self.bottom_settle_elapsed / self.bottom_settle_span;
            // Constant deceleration: velocity falls linearly to zero, so half the time
            // still leaves a quarter of the row visible. The shared UI ease is much more
            // front-loaded (only ~4% remains halfway through) and made a nominal 600 ms
            // stop look finished after its first few frames.
            let remaining = 1.0 - t;
            self.current =
                self.target + (self.bottom_settle_from - self.target) * remaining * remaining;
            if self.bottom_settle_elapsed + PRECISE_TIME_EPSILON >= self.bottom_settle_span {
                self.current = self.target;
                self.cancel_bottom_settle();
            }
            return true;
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

    /// The user's viewport placement without the Lift translation.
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

    fn drain(resampler: &mut PreciseScrollResampler, hz: f64) -> Vec<f64> {
        let mut frames = Vec::new();
        while resampler.is_pending() {
            frames.push(resampler.advance(1.0 / hz));
            assert!(frames.len() < 1_000, "precise-scroll queue never drained");
        }
        frames
    }

    #[test]
    fn sixty_hz_input_fills_both_frames_of_a_120_hz_display() {
        let mut resampler = PreciseScrollResampler::default();
        resampler.begin();
        resampler.push(2.0, 10.0);

        let first = resampler.advance(1.0 / 120.0);
        let second = resampler.advance(1.0 / 120.0);
        assert!((first - 1.0).abs() < 1e-9, "first frame moved {first}");
        assert!((second - 1.0).abs() < 1e-9, "second frame moved {second}");
        assert!(!resampler.is_pending());
    }

    #[test]
    fn native_120_hz_input_converges_to_one_input_step_per_frame() {
        let mut resampler = PreciseScrollResampler::default();
        let mut displayed = Vec::new();
        for sample in 0..24 {
            resampler.push(1.0, 15.0 + f64::from(sample) / 120.0);
            displayed.push(resampler.advance(1.0 / 120.0));
        }
        let total =
            displayed.iter().sum::<f64>() + drain(&mut resampler, 120.0).iter().sum::<f64>();

        assert!((total - 24.0).abs() < 1e-9);
        assert!(
            displayed[5..].iter().all(|step| (step - 1.0).abs() < 0.01),
            "steady 120 Hz steps were {displayed:?}"
        );
    }

    #[test]
    fn decaying_120_hz_momentum_leaves_at_most_one_display_frame() {
        let mut resampler = PreciseScrollResampler::default();
        let mut delta = 0.8;
        let mut expected = 0.0;
        let mut displayed = 0.0;
        for sample in 0..170 {
            expected += delta;
            resampler.push(delta, 18.0 + f64::from(sample) / 120.0);
            displayed += resampler.advance(1.0 / 120.0);
            delta *= 0.965;
        }

        let tail = drain(&mut resampler, 120.0);
        assert!(
            tail.len() <= 1,
            "momentum left {} display frames after its last sample: {tail:?}",
            tail.len()
        );
        displayed += tail.iter().sum::<f64>();
        assert!((displayed - expected).abs() < 1e-9);
    }

    #[test]
    fn momentum_end_flushes_a_stalled_queue_in_one_frame() {
        let mut resampler = PreciseScrollResampler::default();
        for sample in 0..6 {
            resampler.push(0.5, 19.0 + f64::from(sample) / 120.0);
        }
        resampler.end();

        assert!((resampler.advance(1.0 / 120.0) - 3.0).abs() < 1e-9);
        assert!(!resampler.is_pending());
    }

    #[test]
    fn taking_a_pending_precise_scroll_preserves_its_exact_distance() {
        let mut resampler = PreciseScrollResampler::default();
        let capacity = resampler.segments.capacity();
        resampler.push(4.0, 19.0);
        assert!((resampler.advance(1.0 / 120.0) - 2.0).abs() < 1e-9);
        resampler.push(1.5, 19.0 + 1.0 / 60.0);

        assert!((resampler.take_pending() - 3.5).abs() < 1e-9);
        assert!(!resampler.is_pending());
        assert_eq!(resampler.advance(1.0 / 120.0), 0.0);
        assert_eq!(resampler.segments.capacity(), capacity);

        // Taking the queue keeps its allocation and state reusable for the next gesture.
        resampler.push(2.0, 20.0);
        assert!((resampler.take_pending() - 2.0).abs() < 1e-9);
    }

    #[test]
    fn momentum_start_does_not_merge_with_the_fingers_final_frame() {
        let mut resampler = PreciseScrollResampler::default();
        resampler.push(4.0, 19.0);
        assert!((resampler.advance(1.0 / 120.0) - 2.0).abs() < 1e-9);
        resampler.end();

        // AppKit may deliver momentum Began before the display link gets a turn. The
        // finger's remaining frame stays first rather than becoming a double-size step.
        resampler.push(1.0, 19.0 + 1.0 / 60.0);
        assert!((resampler.advance(1.0 / 120.0) - 2.0).abs() < 1e-9);
        assert!((resampler.advance(1.0 / 120.0) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn precise_scroll_preserves_slow_and_fast_distances_exactly() {
        for distance in [0.03, 0.4, 3.0, 18.0] {
            let mut resampler = PreciseScrollResampler::default();
            let mut expected = 0.0;
            let mut displayed = 0.0;
            for sample in 0..12 {
                let delta = distance * (1.0 + f64::from(sample % 3) * 0.15);
                expected += delta;
                resampler.push(delta, 20.0 + f64::from(sample) / 60.0);
                // A 120 Hz display has two opportunities between 60 Hz input samples.
                displayed += resampler.advance(1.0 / 120.0);
                displayed += resampler.advance(1.0 / 120.0);
            }
            displayed += drain(&mut resampler, 120.0).iter().sum::<f64>();
            assert!(
                (displayed - expected).abs() < 1e-9,
                "distance {distance}: received {expected}, displayed {displayed}"
            );
        }
    }

    #[test]
    fn resampling_never_overshoots_the_latest_reported_position() {
        let mut resampler = PreciseScrollResampler::default();
        resampler.push(7.25, 30.0);
        resampler.end();

        let frames = drain(&mut resampler, 120.0);
        assert!(frames.iter().all(|step| *step >= 0.0));
        assert!((frames.iter().sum::<f64>() - 7.25).abs() < 1e-9);
    }

    #[test]
    fn a_direction_reversal_cancels_unshown_distance_without_a_snap_back() {
        let mut resampler = PreciseScrollResampler::default();
        resampler.push(4.0, 40.0);
        let shown_before_turn = resampler.advance(1.0 / 120.0);
        resampler.push(-3.0, 40.0 + 1.0 / 60.0);

        let after_turn = drain(&mut resampler, 120.0);
        let total = shown_before_turn + after_turn.iter().sum::<f64>();
        assert!((total - 1.0).abs() < 1e-9, "net distance was {total}");
        assert!(
            after_turn
                .windows(2)
                .all(|pair| pair[0].signum() == pair[1].signum()),
            "the drained tail reversed twice: {after_turn:?}"
        );
    }

    #[test]
    fn ending_a_gesture_keeps_its_tail_but_resets_the_next_sample_rate() {
        let mut resampler = PreciseScrollResampler::default();
        resampler.push(4.0, 50.0);
        let first = resampler.advance(1.0 / 120.0);
        resampler.end();
        let tail = drain(&mut resampler, 120.0).iter().sum::<f64>();
        assert!((first + tail - 4.0).abs() < 1e-9);

        resampler.push(2.0, 60.0);
        assert!((resampler.advance(1.0 / 120.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_phase_only_begin_does_not_strand_the_previous_tail() {
        let mut resampler = PreciseScrollResampler::default();
        resampler.push(4.0, 70.0);
        let first = resampler.advance(1.0 / 120.0);
        resampler.begin();
        let tail = drain(&mut resampler, 120.0).iter().sum::<f64>();
        assert!((first + tail - 4.0).abs() < 1e-9);
    }

    #[test]
    fn sub_epsilon_visible_drags_accumulate_instead_of_being_dropped() {
        let mut scroll = ScrollAnimator::new();
        for _ in 0..10 {
            assert!(scroll.drag_visible(0.000_2, 12.0, 100.0));
            assert!(
                !scroll.normalize_dead_zone(12.0),
                "a real micro-delta was mistaken for the invisible anchor interval"
            );
        }
        assert!((scroll.visible_position(12.0) - 0.002).abs() < 1e-12);
    }

    #[test]
    fn every_visible_precise_bottom_crossing_has_a_short_monotonic_settle() {
        // Sweep phase alignments, speeds and common display rates. Values just above the
        // completion epsilon establish the sub-pixel edge; 18 rows covers a coalesced
        // fast flick that reaches the boundary in one sample.
        for hz in [60.0, 90.0, 120.0, 144.0, 240.0] {
            for remaining in [0.001_1, 0.002, 0.01, 0.09, 0.10, 0.11, 0.5, 3.0, 18.0] {
                let mut scroll = ScrollAnimator::new();
                assert!(scroll.drag_visible(remaining, 0.0, 100.0));
                assert!(scroll.settle_precise_bottom_crossing(-(remaining + 0.01), 0.0, 0.6));

                let retained = remaining.min(PRECISE_BOTTOM_SETTLE_MAX_LINES);
                let expected_span = 0.6
                    * (retained / PRECISE_BOTTOM_SETTLE_MAX_LINES)
                        .sqrt()
                        .clamp(PRECISE_BOTTOM_SETTLE_MIN_SPAN_FRACTION, 1.0);
                assert!(
                    (scroll.position() - retained).abs() < 1e-12,
                    "{hz} Hz crossing retained {} lines from {remaining}",
                    scroll.position()
                );
                assert!(scroll.is_settling_to_visible_bottom(0.0));

                let mut positions = vec![scroll.position()];
                while scroll.is_animating() {
                    scroll.advance(1.0 / hz);
                    positions.push(scroll.position());
                    assert!(
                        (positions.len() - 1) as f64 / hz <= expected_span + 1.0 / hz,
                        "{hz} Hz bottom settle lasted too long from {remaining}: {positions:?}"
                    );
                }

                if retained >= 0.01 {
                    assert!(positions.len() > 2, "visible settle completed in one frame");
                }
                assert!(
                    positions.windows(2).all(|pair| pair[1] < pair[0]),
                    "{hz} Hz bottom settle paused or reversed from {remaining}: {positions:?}"
                );
                assert_eq!(scroll.position(), 0.0);
                assert!(!scroll.is_settling_to_visible_bottom(0.0));
            }
        }
    }

    #[test]
    fn reversing_away_from_bottom_cancels_the_edge_settle_immediately() {
        let mut scroll = ScrollAnimator::new();
        assert!(scroll.drag_visible(0.09, 0.0, 100.0));
        assert!(scroll.settle_precise_bottom_crossing(-0.10, 0.0, 0.6));
        scroll.advance(1.0 / 120.0);
        let before_reverse = scroll.position();

        assert!(scroll.drag_visible(0.02, 0.0, 100.0));
        assert!(!scroll.is_animating());
        assert!(!scroll.is_settling_to_visible_bottom(0.0));
        assert!((scroll.position() - (before_reverse + 0.02)).abs() < 1e-12);
    }

    #[test]
    fn an_absolute_destination_cancels_the_old_bottom_settle_before_retargeting() {
        let mut scroll = ScrollAnimator::new();
        assert!(scroll.drag_visible(18.0, 0.0, 100.0));
        assert!(scroll.settle_precise_bottom_crossing(-20.0, 0.0, 0.6));
        scroll.advance(0.1);
        let before = scroll.position();

        scroll.glide_to(80.0, 100.0);
        assert!(!scroll.is_settling_to_visible_bottom(0.0));
        assert_eq!(scroll.position(), before);
        assert_eq!(scroll.target(), 80.0);

        scroll.advance(1.0 / 120.0);
        assert!(scroll.position() > before);
        assert!(
            scroll.position() < before + 20.0,
            "retarget jumped to {} from {before}",
            scroll.position()
        );
    }

    #[test]
    fn disabling_motion_lands_an_active_bottom_settle_immediately() {
        let mut scroll = ScrollAnimator::new();
        assert!(scroll.drag_visible(18.0, 0.0, 100.0));
        assert!(scroll.settle_precise_bottom_crossing(-20.0, 0.0, 0.6));
        scroll.advance(0.1);
        assert!(scroll.position() > 0.0);

        assert!(scroll.finish_bottom_settle());
        assert_eq!(scroll.position(), 0.0);
        assert!(!scroll.is_animating());
        assert!(scroll.is_at_bottom());
        assert!(!scroll.finish_bottom_settle());
    }

    #[test]
    fn a_fast_bottom_crossing_applies_the_distance_and_settles_only_the_last_row() {
        for hz in [60.0, 120.0] {
            let mut scroll = ScrollAnimator::new();
            assert!(scroll.drag_visible(18.0, 0.0, 100.0));
            assert!(scroll.settle_precise_bottom_crossing(-20.0, 0.0, 0.6));
            assert_eq!(scroll.position(), PRECISE_BOTTOM_SETTLE_MAX_LINES);

            let mut frames = 0;
            while scroll.is_animating() {
                scroll.advance(1.0 / hz);
                frames += 1;
                assert!(
                    f64::from(frames) / hz <= 0.6 + 1.0 / hz,
                    "{hz} Hz bottom settle recreated a long momentum tail"
                );
            }
            assert_eq!(scroll.position(), 0.0);
        }
    }

    #[test]
    fn six_hundred_ms_bottom_settle_has_visible_motion_at_half_time() {
        let mut scroll = ScrollAnimator::new();
        assert!(scroll.drag_visible(18.0, 0.0, 100.0));
        assert!(scroll.settle_precise_bottom_crossing(-20.0, 0.0, 0.6));

        for _ in 0..36 {
            assert!(scroll.advance(1.0 / 120.0));
        }
        assert!(
            (scroll.position() - 0.25).abs() < 1e-9,
            "half-time position was {} instead of one quarter-row",
            scroll.position()
        );
        assert!(scroll.is_settling_to_visible_bottom(0.0));

        for _ in 0..36 {
            assert!(scroll.advance(1.0 / 120.0));
        }
        assert_eq!(scroll.position(), 0.0);
        assert!(!scroll.is_animating());
        assert!(scroll.is_at_bottom());
    }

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

    #[test]
    fn finishing_viewport_motion_lands_the_target_without_touching_feed() {
        let mut scroll = ScrollAnimator::new();
        scroll.glide(6.0, 100.0);
        assert!(scroll.is_animating());
        assert!(scroll.finish_viewport_motion());
        assert_eq!(scroll.position(), 6.0);
        assert_eq!(scroll.target(), 6.0);
        assert!(!scroll.is_animating());

        assert!(
            !scroll.finish_viewport_motion(),
            "settled state moved twice"
        );

        scroll.note_feed(2.0, 1.0, false);
        assert!(scroll.feed_is_animating());
        assert!(!scroll.finish_viewport_motion());
        assert!(
            scroll.feed_is_animating(),
            "the scroll setting must not disable output Lift"
        );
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

    /// Lift slides up by the new line's height and lands on zero.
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

    /// The renamed modes retain the exact one-row timing users already had: Smooth is
    /// the ordinary feed lift, while Spring is the feed half of the former Snap mode.
    #[test]
    fn smooth_and_spring_keep_their_shipped_one_row_durations() {
        let mut smooth = ScrollAnimator::new();
        assert_eq!(smooth.note_feed(1.0, 1.0, false), 0.250);

        let mut spring = ScrollAnimator::new();
        assert_eq!(spring.note_feed(1.0, 1.0, true), 0.400);
    }

    /// Spring is the one Lift curve that passes its destination and comes back.
    #[test]
    fn only_spring_overshoots_its_feed() {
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
        assert!(peak_of(true) < -1e-6, "Spring never overshot");
        assert_eq!(peak_of(false), 0.0, "Smooth overshot");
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
    fn a_large_spring_backlog_degrades_to_linear_catch_up() {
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
