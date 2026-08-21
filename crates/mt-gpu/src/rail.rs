//! The auto-hiding scroll rail.
//!
//! "Scroll Indicator.dc.html" (`~/Downloads/Metal Terminal App Design/`), card `12a`,
//! is the picked direction over the `scroll` catalogue entry's 6 pt gutter + track +
//! marks — that entry went with the catalogue on 2026-08-19; this is what shipped
//! instead: a 3 pt hairline thumb, nothing else. "Answers 'where am I' and
//! nothing else — the cheapest honest indicator." Its own engineering note: *"Auto-hide
//! belongs to the pointer, not the buffer: fade a second after the last wheel event,
//! not a second after the last line."* — so [`Rail::note_scroll`] is wired to user
//! gestures only; content arriving never touches it.

/// Seconds of inactivity before the rail starts fading out.
const HIDE_AFTER: f64 = 0.9;

/// Time constant of the opacity's exponential approach to its target.
const FADE_TAU: f64 = 0.12;

/// Below this the fade has arrived; carrying on would burn frames on an invisible delta.
///
/// Chosen so the *settling time* (`FADE_TAU · ln(1/SETTLED)`) lands near the mockup's
/// own `transition: opacity .4s ease` — 0.035 gives ≈0.40 s. The first cut used 0.002,
/// which looked like the same idiom but actually settles in `0.12·ln(500) ≈ 0.75 s`:
/// almost twice the picked design's own number, and the extra ~0.35 s lands on both
/// edges of every gesture (fade-in *and* fade-out), each one a `redraw`-true window
/// that rebuilds the whole chrome layer a frame at a time. Caught by measuring against
/// the actual constants instead of eyeballing "looks about right."
const SETTLED: f64 = 0.035;

/// What one [`Rail::advance`] call learned, split in two because the two halves cost
/// different things: keeping the pacer awake is a timestamp comparison, while a chrome
/// redraw re-shapes the status bar's text and every other chrome element sharing its
/// draw list (`crate::elements::statusbar` allocates nothing on a cache hit, but still
/// re-lays-out glyphs on every call — there is no free redraw in this layer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tick {
    /// Ask the pacer for another frame — needed for the whole hold window, not just
    /// while the fade is moving, or nothing would be there to notice the hold expire.
    pub keep_awake: bool,
    /// The opacity actually moved this call — only then does the chrome layer need to
    /// be rebuilt. False for the ~0.9 s most of a hold sits flat at 1.0 doing nothing.
    pub redraw: bool,
}

/// Fade state for the rail. Position and length are never animated — the design note
/// is explicit that only opacity eases.
#[derive(Debug, Clone, Copy)]
pub struct Rail {
    last_scroll: f64,
    opacity: f64,
    /// A thumb drag is live. Pins the target at 1.0 regardless of the hide timer —
    /// without this, holding the mouse still mid-drag (or dragging into a clamped end,
    /// where `scroll_drag` sees a sub-epsilon delta and never calls `note_scroll`) lets
    /// the rail fade out from under the cursor while the button is still down.
    dragging: bool,
}

impl Default for Rail {
    fn default() -> Self {
        Self {
            last_scroll: f64::NEG_INFINITY,
            opacity: 0.0,
            dragging: false,
        }
    }
}

impl Rail {
    pub fn new() -> Self {
        Self::default()
    }

    /// A wheel notch or trackpad delta actually moved the viewport. Only the gesture
    /// resets the hide timer — output arriving must not, or a streaming build would
    /// glue the rail on screen for as long as it runs.
    pub fn note_scroll(&mut self, now: f64) {
        self.last_scroll = now;
    }

    /// Starts or ends a thumb drag. Ending one resets the hide timer from *now* rather
    /// than snapping straight to invisible — releasing the mouse still reads as the
    /// most recent gesture, the same as a wheel notch would.
    pub fn set_dragging(&mut self, dragging: bool, now: f64) {
        self.dragging = dragging;
        if !dragging {
            self.note_scroll(now);
        }
    }

    /// Eases opacity toward its target and reports what changed. `redraw` is `false`
    /// for the flat plateau in the middle of a hold — the thumb's *position* moving
    /// during active scrolling is a separate signal the caller already has (a real
    /// `scroll_drag`/`scroll_glide` delta), not something this type tracks.
    pub fn advance(&mut self, now: f64, dt: f64) -> Tick {
        let before = self.opacity;
        let held = self.dragging || now - self.last_scroll < HIDE_AFTER;
        let target = if held { 1.0 } else { 0.0 };
        let k = 1.0 - (-dt / FADE_TAU).exp();
        self.opacity += (target - self.opacity) * k;
        if (target - self.opacity).abs() < SETTLED {
            self.opacity = target;
        }
        Tick {
            keep_awake: held || (target - self.opacity).abs() >= SETTLED,
            redraw: self.opacity != before,
        }
    }

    #[must_use]
    pub fn opacity(&self) -> f64 {
        self.opacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scroll_fades_the_rail_in_within_the_hold_window() {
        let mut rail = Rail::new();
        rail.note_scroll(0.0);
        let mut now = 0.0;
        let mut tick = rail.advance(now, 0.0);
        // Well inside `HIDE_AFTER` (0.9 s), so the fade-in has time to settle but the
        // hide timer has not fired yet.
        while now < 0.5 {
            now += 1.0 / 120.0;
            tick = rail.advance(now, 1.0 / 120.0);
        }
        assert!(rail.opacity() > 0.95, "the rail never reached full opacity");
        // True because the hide timer has not elapsed, not because opacity is moving —
        // `advance` must keep requesting frames through the whole hold window so the
        // hide check itself keeps running.
        assert!(
            tick.keep_awake,
            "advance stopped requesting frames inside the hold window"
        );
    }

    #[test]
    fn the_rail_fades_back_out_once_the_hold_window_elapses() {
        let mut rail = Rail::new();
        rail.note_scroll(0.0);
        let mut now = 0.0;
        // Past `HIDE_AFTER` and several fade time-constants beyond it, with no further
        // scroll — the rail should have eased all the way back to invisible.
        while now < 1.5 {
            now += 1.0 / 120.0;
            rail.advance(now, 1.0 / 120.0);
        }
        assert_eq!(rail.opacity(), 0.0, "the rail never faded back out");
    }

    #[test]
    fn content_arriving_does_not_reset_the_hide_timer() {
        let mut rail = Rail::new();
        rail.note_scroll(0.0);
        for i in 1..2000 {
            let now = i as f64 * 0.001;
            // Simulate a frame tick for every line of a streaming build. `note_scroll`
            // is deliberately never called here — content is not a gesture.
            rail.advance(now, 0.001);
        }
        assert_eq!(rail.opacity(), 0.0, "output alone kept the rail visible");
    }

    #[test]
    fn a_second_scroll_before_the_fade_finishes_extends_the_hold() {
        let mut rail = Rail::new();
        rail.note_scroll(0.0);
        rail.advance(0.5, 0.5);
        assert!(rail.opacity() > 0.0, "did not fade in at all by 0.5 s");
        // Re-scroll just before the 0.9 s hide would fire.
        rail.note_scroll(0.8);
        let tick = rail.advance(0.85, 0.05);
        assert!(tick.keep_awake, "the renewed hold window was not honoured");
        assert!(
            rail.opacity() > 0.0,
            "opacity collapsed despite the renewed scroll"
        );
    }

    /// The whole point of splitting `Tick` in two: a settled hold must stay silent on
    /// `redraw` so a scroll gesture does not glue the status bar's text-shaping cost to
    /// the screen for the entire ~0.9 s the rail sits still and fully visible.
    #[test]
    fn a_settled_hold_does_not_ask_for_a_redraw() {
        let mut rail = Rail::new();
        rail.note_scroll(0.0);
        let mut now = 0.0;
        // `advance` snaps to the target once within `SETTLED`; 0.7 s is past the ≈0.4 s
        // settling time and still short of the 0.9 s hide, so the plateau is real.
        while now < 0.7 {
            now += 1.0 / 120.0;
            rail.advance(now, 1.0 / 120.0);
        }
        assert_eq!(rail.opacity(), 1.0, "not settled yet — test setup is wrong");
        let tick = rail.advance(now + 1.0 / 120.0, 1.0 / 120.0);
        assert!(
            tick.keep_awake,
            "must still ask to stay awake, to catch the hide timer"
        );
        assert!(
            !tick.redraw,
            "a settled, unmoving rail asked for a redraw anyway"
        );
    }

    #[test]
    fn a_fresh_rail_never_shows_before_any_scroll() {
        let rail = Rail::new();
        assert_eq!(rail.opacity(), 0.0);
    }

    /// The bug the advisor caught: holding the thumb still mid-drag stops generating
    /// scroll deltas, so nothing would call `note_scroll` — without the `dragging` pin
    /// the rail fades out from under a cursor that is still holding the mouse button.
    #[test]
    fn a_live_drag_holds_the_rail_visible_with_no_scroll_deltas_at_all() {
        let mut rail = Rail::new();
        rail.set_dragging(true, 0.0);
        let mut now = 0.0;
        // Well past `HIDE_AFTER` with the pointer held still — no `note_scroll` calls.
        while now < 3.0 {
            now += 1.0 / 120.0;
            rail.advance(now, 1.0 / 120.0);
        }
        assert_eq!(
            rail.opacity(),
            1.0,
            "a live drag let the rail fade out under the cursor"
        );
    }

    #[test]
    fn releasing_a_drag_starts_the_normal_hide_timer_from_the_release() {
        let mut rail = Rail::new();
        rail.set_dragging(true, 0.0);
        rail.advance(0.1, 0.1);
        rail.set_dragging(false, 5.0);
        // Immediately after release the rail must still be visible — release is itself
        // a gesture, not a cue to vanish on the spot.
        let tick = rail.advance(5.05, 0.05);
        assert!(
            rail.opacity() > 0.0,
            "the rail vanished the instant the drag ended"
        );
        assert!(tick.keep_awake);
    }
}
