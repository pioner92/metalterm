//! Three-state present pacing (RENDERER §1).
//!
//! Burning 120 fps to redraw an unchanged grid is indefensible on a laptop. Frames are
//! submitted only when something is actually moving, and every effect has a known
//! finite duration, so "something is moving" is a timestamp comparison rather than a
//! guess.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cadence {
    /// Display-native rate: input, PTY output, or a live animation.
    Active,
    /// Nothing to draw. No frames submitted at all.
    Idle,
    /// Window occluded or not key. No frames submitted.
    Suspended,
}

/// Idle threshold: how long after the last activity we stop submitting frames.
///
/// RENDERER §1 specifies 400 ms. It matters for latency as well as power: a keystroke
/// marks activity, and the shell's echo lands one or two frames later, so the window has
/// to outlast the round trip comfortably.
const IDLE_AFTER: f64 = 0.400;

pub struct Pacer {
    dirty: bool,
    last_activity: f64,
    animations_live_until: f64,
    /// Next scheduled cursor-blink transition. The blink is the only unbounded
    /// animator, so on an otherwise idle terminal we wake for its two transition
    /// instants rather than rendering continuously.
    next_blink: Option<f64>,
    occluded: bool,
    key: bool,
    /// One frame owed to a window that is not key: it has something new to show and no
    /// cadence of its own to show it with.
    owed: bool,
}

impl Default for Pacer {
    fn default() -> Self {
        Self::new()
    }
}

impl Pacer {
    pub fn new() -> Self {
        Self {
            dirty: true,
            last_activity: 0.0,
            animations_live_until: 0.0,
            next_blink: None,
            occluded: false,
            key: true,
            owed: false,
        }
    }

    /// A keystroke, PTY output, or pointer movement over the grid.
    pub fn note_activity(&mut self, now: f64) {
        self.dirty = true;
        self.last_activity = now;
    }

    /// Called when an effect is enqueued. `duration` is the effect's known length.
    pub fn note_animation(&mut self, now: f64, duration: f64) {
        self.dirty = true;
        self.animations_live_until = self.animations_live_until.max(now + duration);
    }

    pub fn set_next_blink(&mut self, at: Option<f64>) {
        self.next_blink = at;
    }

    pub fn set_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
    }

    pub fn set_key(&mut self, key: bool) {
        // Resigning key still owes one frame. Whatever changed while this window was key
        // has not been presented yet — the command palette closing behind `open settings`
        // is the case that found this — and a window suspended on the spot holds that
        // stale frame until something makes it key again.
        if self.key && !key && self.dirty {
            self.owed = true;
        }
        self.key = key;
    }

    /// Something changed that this window must show even though it is not key.
    ///
    /// A settings window is a second window: every terminal behind it is unfocused, and
    /// `Suspended` means they sat on a stale frame until clicked. This is deliberately
    /// **not** what `note_activity` does — pty output arriving behind a settings window is
    /// exactly the traffic `Suspended` exists to skip. Only a change the user just made
    /// somewhere else buys a frame.
    pub fn wake_once(&mut self, now: f64) {
        self.dirty = true;
        self.last_activity = now;
        self.owed = true;
    }

    pub fn cadence(&self, now: f64) -> Cadence {
        // Occlusion is not negotiable: an invisible window has nowhere to put the frame.
        if self.occluded {
            return Cadence::Suspended;
        }
        if !self.key {
            return if self.owed {
                Cadence::Active
            } else {
                Cadence::Suspended
            };
        }
        if self.dirty
            || now < self.animations_live_until
            || now - self.last_activity < IDLE_AFTER
            || self.next_blink.is_some_and(|t| now >= t)
        {
            Cadence::Active
        } else {
            Cadence::Idle
        }
    }

    /// Whether to submit a frame now. Clears the one-shot dirty flag.
    pub fn should_render(&mut self, now: f64) -> bool {
        let render = self.cadence(now) == Cadence::Active;
        if render {
            self.dirty = false;
            self.owed = false;
        }
        render
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_idle_after_the_threshold_with_no_animation() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        assert!(p.should_render(1.0));
        assert_eq!(p.cadence(1.2), Cadence::Active, "inside the idle window");
        assert_eq!(p.cadence(1.5), Cadence::Idle, "past the idle window");
    }

    #[test]
    fn a_live_animation_holds_the_active_state_past_the_idle_window() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.note_animation(1.0, 2.0);
        p.should_render(1.0);
        assert_eq!(p.cadence(2.5), Cadence::Active);
        assert_eq!(p.cadence(3.5), Cadence::Idle, "animation has expired");
    }

    #[test]
    fn animation_windows_extend_but_never_shorten() {
        let mut p = Pacer::new();
        p.note_animation(1.0, 2.0);
        p.note_animation(1.1, 0.1);
        assert_eq!(p.cadence(2.9), Cadence::Active, "the longer window wins");
    }

    #[test]
    fn occlusion_and_resign_key_beat_everything() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.note_animation(1.0, 10.0);
        p.set_occluded(true);
        assert_eq!(p.cadence(1.0), Cadence::Suspended);
        p.set_occluded(false);
        // Nothing outstanding, so resigning key suspends on the spot.
        p.should_render(1.0);
        p.set_key(false);
        assert_eq!(p.cadence(1.0), Cadence::Suspended);
    }

    /// A window that resigns key mid-change still shows the change.
    ///
    /// `open settings` from the command palette is the case: the palette closes, the new
    /// window takes key, and this window suspends before it ever draws the close — so the
    /// palette stays on screen behind the settings window until something wakes it.
    #[test]
    fn resigning_key_with_a_pending_change_owes_one_frame() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        assert_eq!(p.cadence(1.0), Cadence::Active, "inside the idle window");

        // The palette closes: dirty again, and not yet drawn.
        p.note_activity(1.0);
        p.set_key(false);
        assert_eq!(
            p.cadence(1.0),
            Cadence::Active,
            "the change is still unshown"
        );
        assert!(p.should_render(1.0));
        assert_eq!(p.cadence(1.0), Cadence::Suspended, "and only the one");
    }

    /// The owed frame is owed once. A window already asleep does not wake for the next
    /// thing the session does behind it.
    #[test]
    fn a_window_that_is_not_key_stays_asleep_through_later_activity() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        p.set_key(false);
        p.note_activity(2.0);
        assert_eq!(p.cadence(2.0), Cadence::Suspended);
    }

    /// A change made in another window reaches this one even while it is unfocused.
    ///
    /// Picking a theme in the settings window leaves every terminal behind it not key.
    /// They adopt the change and then have to *show* it — without this they held the old
    /// theme until clicked, and so did every other setting.
    #[test]
    fn a_setting_changed_elsewhere_wakes_an_unfocused_window_once() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        p.set_key(false);
        p.should_render(1.0);
        assert_eq!(
            p.cadence(2.0),
            Cadence::Suspended,
            "asleep behind the panel"
        );

        p.wake_once(2.0);
        assert_eq!(p.cadence(2.0), Cadence::Active);
        assert!(p.should_render(2.0));
        assert_eq!(
            p.cadence(2.0),
            Cadence::Suspended,
            "one frame, then back to sleep"
        );
    }

    #[test]
    fn an_idle_terminal_wakes_for_a_blink_transition() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        assert_eq!(p.cadence(2.0), Cadence::Idle);
        p.set_next_blink(Some(2.5));
        assert_eq!(p.cadence(2.4), Cadence::Idle, "not yet");
        assert_eq!(p.cadence(2.6), Cadence::Active, "blink transition due");
    }
}

#[cfg(test)]
mod idle_regression {
    use super::*;

    /// An idle terminal must submit **no** frames (RENDERER §1), and a scheduled blink
    /// must not quietly defeat that.
    ///
    /// Regression: `Cursor::next_blink_transition` returned `now + 0.05` as a
    /// placeholder, so every frame scheduled a wake 50 ms later and the pacer never
    /// reached Idle — roughly 20 fps forever, on a terminal with nothing happening.
    #[test]
    fn a_scheduled_blink_does_not_hold_the_pacer_awake() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        assert_eq!(
            p.cadence(2.0),
            Cadence::Idle,
            "should be idle before any blink"
        );

        // A blink transition genuinely due wakes us for that instant.
        p.set_next_blink(Some(2.5));
        assert_eq!(p.cadence(2.6), Cadence::Active);
        p.should_render(2.6);

        // Simulate the renderer rescheduling from the frame it just drew. With a real
        // transition time, the next one is most of a blink period away, so the terminal
        // goes back to sleep in between.
        p.set_next_blink(Some(2.6 + 0.9));
        assert_eq!(
            p.cadence(2.65),
            Cadence::Idle,
            "rescheduling the blink kept the pacer awake"
        );
        assert_eq!(
            p.cadence(3.6),
            Cadence::Active,
            "the next transition is due"
        );
    }

    #[test]
    fn no_blink_scheduled_means_fully_idle() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        p.set_next_blink(None);
        for t in [2.0, 10.0, 100.0, 10_000.0] {
            assert_eq!(
                p.cadence(t),
                Cadence::Idle,
                "woke at t={t} with no blink due"
            );
        }
    }
}
