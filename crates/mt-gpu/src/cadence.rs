//! Three-state present pacing.
//!
//! Burning 120 fps to redraw an unchanged grid is indefensible on a laptop. Frames are
//! submitted only when something is actually moving. Bounded effects use an end
//! timestamp; the few continuous effects own an explicit transition or throttled
//! cadence instead of keeping the display-native loop alive by accident.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cadence {
    /// Display-native rate: input, PTY output, or a live animation.
    Active,
    /// Nothing to draw. No frames submitted at all.
    Idle,
    /// Window occluded, or no frame is due at the throttled background cadence.
    /// No frames submitted.
    Suspended,
    /// A synchronized-output block (DECSET `?2026`) is assembling. No frames submitted —
    /// not because there is nothing to draw, but because what there is to draw is half a
    /// screen. Distinct from `Idle` so a held pane is legible in the frame report and
    /// cannot be mistaken for a pane with nothing to say.
    Held,
}

/// Idle threshold: how long after the last activity we stop submitting frames.
///
/// The design specifies 400 ms. It matters for latency as well as power: a keystroke
/// marks activity, and the shell's echo lands one or two frames later, so the window has
/// to outlast the round trip comfortably.
const IDLE_AFTER: f64 = 0.400;

/// Visible background windows coalesce output into at most twenty presentations a second.
/// This matches the presentation-independent model pump: fast enough for progress to read
/// as live, while a flood costs one sixth of a 120 Hz foreground window.
const BACKGROUND_FRAME_INTERVAL: f64 = 0.050;

/// Smooth enough for a tiny opacity breath without paying display-native 60/120 FPS.
const COMMAND_STATUS_FRAME_INTERVAL: f64 = 1.0 / 30.0;

pub struct Pacer {
    dirty: bool,
    last_activity: f64,
    animations_live_until: f64,
    /// Next scheduled cursor-blink transition. On an otherwise idle terminal we wake
    /// only for its two transition instants rather than rendering continuously.
    next_blink: Option<f64>,
    /// Next scheduled SGR 5 transition, kept apart from the caret's because the two
    /// stop for different reasons: the caret gives up after ten idle seconds
    /// (`BLINK_IDLE_STOP`), while blinking text blinks for as long as it is on screen.
    /// Sharing one slot let whichever was written second silence the other.
    next_cell_blink: Option<f64>,
    /// A visible renderer-owned running point is breathing in the shader. Unlike bounded
    /// effects it has no end timestamp, so it receives an explicit, throttled cadence.
    command_status_pulse: bool,
    /// Renderer-clock origin of the current pulse run. Restarting from full opacity when
    /// the point appears or resumes prevents a static frame from jumping into mid-cycle.
    command_status_pulse_started_ms: u32,
    last_command_status_frame: f64,
    occluded: bool,
    key: bool,
    /// Whether idle and background presentation are allowed to save power. Disabling it
    /// keeps every visible, unheld window at its configured display cadence.
    energy_saving: bool,
    /// Terminal content changed while a background window may have no foreground cadence
    /// to present it with. Kept set through any bounded animation that content started.
    /// Separate from `dirty`: drawing a scroll frame itself calls `note_activity`, and
    /// using that flag here would turn one background gesture into an unbounded frame loop.
    background_dirty: bool,
    /// Last frame submitted while the window was not key, for the 20 Hz ceiling.
    last_background_frame: f64,
    /// One frame owed to a window that is not key: it has something new to show and no
    /// cadence of its own to show it with.
    owed: bool,
    /// A synchronized-output block is holding this pane's presentation. Owned by
    /// [`SyncGate`], which is where the deadline and the mode bit are reconciled; the
    /// pacer only reads the verdict.
    sync_block: bool,
    /// Last time the pointer itself acted on this view — click, drag, or wheel.
    /// Kept apart from `last_activity` because that field is also written by PTY
    /// output (`poll_session`'s `session.pump`), and the `!key` branch of
    /// `cadence()` must tell the two apart: a program painting behind an
    /// unfocused window must not wake it (that is what `Suspended` exists to
    /// prevent), but the pointer actually touching that window must, or it loses
    /// the hover-scroll every other terminal gets for free from AppKit's own
    /// event delivery.
    input_last_activity: f64,
    /// Renderer-owned continuation of direct pointer input. Separate from
    /// `animations_live_until`: PTY/content animation must not wake a background pane,
    /// while a bounded trackpad boundary exit must be allowed to present its endpoint.
    input_animations_live_until: f64,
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
            next_cell_blink: None,
            command_status_pulse: false,
            command_status_pulse_started_ms: 0,
            last_command_status_frame: f64::NEG_INFINITY,
            occluded: false,
            key: true,
            // `Renderer::apply_all_settings` replaces this before the first frame. A bare
            // pacer keeps the conservative policy so its pacing primitives remain usable
            // without constructing the settings stack around them.
            energy_saving: true,
            background_dirty: false,
            last_background_frame: f64::NEG_INFINITY,
            owed: false,
            sync_block: false,
            input_last_activity: 0.0,
            input_animations_live_until: 0.0,
        }
    }

    /// A keystroke, PTY output, or pointer movement over the grid.
    pub fn note_activity(&mut self, now: f64) {
        self.dirty = true;
        self.last_activity = now;
    }

    /// Visible terminal content changed. Unlike generic activity, this also buys a
    /// throttled frame while the window is visible but not key.
    pub fn note_content_activity(&mut self, now: f64) {
        self.note_activity(now);
        self.background_dirty = true;
    }

    /// The pointer itself acting on this view: a click, a drag, or a wheel/trackpad
    /// scroll. Everything `note_activity` does, plus the one signal that is allowed
    /// to wake a window that is not key — see `input_last_activity`.
    pub fn note_input_activity(&mut self, now: f64) {
        self.note_activity(now);
        self.input_last_activity = now;
    }

    /// Keeps a bounded pointer-owned animation drawing in a visible non-key window.
    /// Callers refresh this with a short horizon only while motion is still active, so
    /// cancellation costs at most that horizon rather than the original animation span.
    pub fn note_input_animation(&mut self, now: f64, duration: f64) {
        self.dirty = true;
        self.input_animations_live_until = self
            .input_animations_live_until
            .max(now + duration.max(0.0));
    }

    /// Called when an effect is enqueued. `duration` is the effect's known length.
    pub fn note_animation(&mut self, now: f64, duration: f64) {
        self.dirty = true;
        self.animations_live_until = self.animations_live_until.max(now + duration);
    }

    pub fn set_next_blink(&mut self, at: Option<f64>) {
        self.next_blink = at;
    }

    /// When SGR 5 next flips, or `None` while no blinking cell is on screen.
    ///
    /// Set from the visible grid, not from the model: a program that left blinking text
    /// in the scrollback and moved on must not keep the window awake, and the answer
    /// costs one counter comparison (`FlagRows::any_blink`).
    pub fn set_next_cell_blink(&mut self, at: Option<f64>) {
        self.next_cell_blink = at;
    }

    pub fn set_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
    }

    /// Enables or disables all presentation throttling for visible windows. Occluded
    /// windows and synchronized-output blocks remain suspended: neither has a complete
    /// frame that can usefully be presented.
    pub fn set_energy_saving(&mut self, enabled: bool) {
        self.energy_saving = enabled;
        if !enabled {
            self.dirty = true;
        }
    }

    pub fn set_key(&mut self, key: bool) {
        // Resigning key still owes one frame. Whatever changed while this window was key
        // has not been presented yet — the command palette closing behind `open settings`
        // is the case that found this — and a window suspended on the spot holds that
        // stale frame until something makes it key again.
        // A live point also owes its static resting frame. Without it the unfocused
        // window freezes at an arbitrary pulse opacity, then visibly jumps to the full
        // restart value when it becomes key again.
        if self.key && !key && (self.dirty || self.command_status_pulse) {
            self.owed = true;
        }
        self.key = key;
    }

    /// Whether a time-only visual may spend CPU updating right now. Terminal output is
    /// still pumped while hidden; this gate is only for cosmetic live animation.
    pub fn allows_live_animation(&self) -> bool {
        self.key && !self.occluded
    }

    /// Enables the 30 FPS shader-only breath for the single visible command-status point.
    pub fn set_command_status_pulse(&mut self, active: bool, now_ms: u32) {
        if self.command_status_pulse != active {
            self.command_status_pulse = active;
            if active {
                self.command_status_pulse_started_ms = now_ms;
            }
            // One frame applies or removes the animated alpha immediately.
            self.dirty = true;
        }
    }

    /// The stable shader phase origin while the pulse is active.
    pub fn command_status_pulse_started_ms(&self) -> Option<u32> {
        self.command_status_pulse
            .then_some(self.command_status_pulse_started_ms)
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

    /// Whether a synchronized-output block is holding this pane. One bool store per
    /// frame from [`SyncGate`]'s verdict; the pane pays nothing else for the mode.
    pub fn set_sync_block(&mut self, held: bool) {
        self.sync_block = held;
    }

    pub fn cadence(&self, now: f64) -> Cadence {
        // Occlusion is not negotiable: an invisible window has nowhere to put the frame.
        if self.occluded {
            return Cadence::Suspended;
        }
        // Ahead of the key check and of every dirty test, because a half-drawn screen is
        // worse than a stale one and this is the one state that outranks *having
        // something to show*. Being here rather than at the `should_render` call site is
        // load-bearing: `should_render` clears `dirty` and `owed` when it returns true,
        // so a gate downstream of that decision would mark the block's own rows drawn
        // and the pane would never present them. See
        // `a_block_holds_the_dirty_flag_rather_than_eating_it`.
        if self.sync_block {
            return Cadence::Held;
        }
        if !self.energy_saving {
            return Cadence::Active;
        }
        if !self.key {
            let background_frame_due = self.background_dirty
                && now - self.last_background_frame >= BACKGROUND_FRAME_INTERVAL;
            return if self.owed
                || now - self.input_last_activity < IDLE_AFTER
                || now < self.input_animations_live_until
                || background_frame_due
            {
                Cadence::Active
            } else {
                Cadence::Suspended
            };
        }
        if self.dirty
            || now < self.animations_live_until
            || now - self.last_activity < IDLE_AFTER
            || self.next_blink.is_some_and(|t| now >= t)
            || self.next_cell_blink.is_some_and(|t| now >= t)
            || self.command_status_pulse
                && now - self.last_command_status_frame >= COMMAND_STATUS_FRAME_INTERVAL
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
            if self.command_status_pulse {
                self.last_command_status_frame = now;
            }
            if !self.key && self.energy_saving {
                self.last_background_frame = now;
                // Keep one final frame owed until a bounded animation has landed at its
                // resting state. Without it the last low-cadence sample can freeze a few
                // milliseconds before the endpoint indefinitely.
                if now >= self.animations_live_until {
                    self.background_dirty = false;
                }
            } else {
                self.background_dirty = false;
            }
        }
        render
    }
}

/// How long a synchronized-output block may hold the screen before the terminal stops
/// believing it.
///
/// The mode is a promise — "I am mid-redraw, do not present" — and a promise from a
/// program that can die holding it. Without a deadline, `CSI ? 2026 h` followed by a
/// `SIGKILL` freezes the pane permanently, which is a far worse failure than the tearing
/// the mode prevents. Other terminals land in the low hundreds of milliseconds; 150 ms is
/// picked here for two reasons this repo can check:
///
/// * **It is enormous next to a real redraw.** A full-screen neovim repaint is a handful
///   of pty reads that this terminal drains in well under one display interval, so 150 ms
///   is ~18 frames of headroom at 120 Hz — a writer would have to be stalled on the
///   kernel, not merely slow, to trip it.
/// * **It is smaller than [`IDLE_AFTER`], which makes arming the wake free.** The write
///   that carried the `h` already called `note_activity` and bought 400 ms of Active
///   cadence; a 150 ms wake fits entirely inside that, so a mode that is off almost
///   always adds exactly zero frames to an idle terminal. A timeout above 400 ms would
///   have to extend the wake window and would start costing power to a feature nobody
///   asked for. See `the_timeout_costs_no_wakefulness_the_pty_write_had_not_already_bought`.
///
/// The upper bound on user-visible harm is one timeout: a dead program freezes the pane
/// for 150 ms, which is under the threshold at which a stall reads as a hang.
pub const SYNC_TIMEOUT: f64 = 0.150;

// The second bullet above, as a build error rather than a comment. Raising the timeout
// past the idle threshold would make the armed wake outlive the activity window the pty
// write already paid for, and a mode that is off almost always would start costing an
// idle terminal frames.
const _: () = assert!(SYNC_TIMEOUT < IDLE_AFTER);

/// What the gate decided this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyncDecision {
    /// Withhold presentation: a block is assembling.
    pub suppress: bool,
    /// Arm a wake this far ahead. `Some` only on the frame a block opens, so the pane is
    /// awake *at* the deadline rather than only if something else happens to wake it.
    pub arm: Option<f64>,
    /// The block outlived [`SYNC_TIMEOUT`]. The mode bit in the model must be cleared.
    pub expired: bool,
}

/// The whole of DECSET `?2026`'s renderer side, as arithmetic over one deadline.
///
/// Kept apart from both the pacer and the model so it can be tested without a GPU, a pty
/// or a clock: everything the mode does is a function of (now, is the mode bit set), and
/// this is that function. The renderer owns one per pane and feeds it the model's bit
/// once per frame, after the parser pump and before the pane decides to render.
///
/// # A block swapped inside one tick
///
/// `l` then `h` inside a single pty read leaves the bit set, and this gate judges the new
/// block against the old block's deadline. The staleness is bounded by one display
/// interval — a deadline that had already passed would have expired and cleared itself on
/// the tick it passed — so the new block gets a slightly *shorter* budget, never a longer
/// one. It fails toward presenting, never toward freezing, and a block shorter than the
/// tick it lives in was never going to withhold a frame anyway. An epoch counter in the
/// model would close the gap and buys nothing for the cost.
#[derive(Debug, Default)]
pub struct SyncGate {
    /// When the block currently held gives up its claim, or `None` when nothing is held.
    until: Option<f64>,
}

impl SyncGate {
    /// Reconcile the model's mode bit with the clock. Two branches and at most one `f64`
    /// compare per frame; the common case — no block, bit clear — is a single test.
    pub fn update(&mut self, now: f64, mode_set: bool) -> SyncDecision {
        if !mode_set {
            // Covers the ordinary close, and also a session that went away mid-block.
            self.until = None;
            return SyncDecision {
                suppress: false,
                arm: None,
                expired: false,
            };
        }
        match self.until {
            // A block already running and still inside its deadline.
            Some(deadline) if now < deadline => SyncDecision {
                suppress: true,
                arm: None,
                expired: false,
            },
            // Expired. Present what is assembled and tell the caller to close the mode:
            // leaving the bit set would make DECRQM answer "still holding" while frames
            // go out, and would leave this gate ready to re-suppress on the next tick.
            Some(_) => {
                self.until = None;
                SyncDecision {
                    suppress: false,
                    arm: None,
                    expired: true,
                }
            }
            // The opening edge. Arming here is the difference between a timeout that is
            // *scheduled* and one that is merely *checked when a frame is attempted*.
            None => {
                self.until = Some(now + SYNC_TIMEOUT);
                SyncDecision {
                    suppress: true,
                    arm: Some(SYNC_TIMEOUT),
                    expired: false,
                }
            }
        }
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
    fn a_zero_duration_animation_buys_exactly_one_frame() {
        let mut p = Pacer::new();
        assert!(p.should_render(0.0), "initial frame was not presented");
        assert_eq!(p.cadence(1.0), Cadence::Idle);

        p.note_animation(1.0, 0.0);
        assert!(p.should_render(1.0), "time-only change did not wake once");
        assert_eq!(
            p.cadence(1.001),
            Cadence::Idle,
            "zero-duration wake leaked into the 400 ms activity window"
        );
    }

    #[test]
    fn command_status_pulse_is_smooth_but_capped_at_thirty_frames_per_second() {
        let mut p = Pacer::new();
        assert!(p.should_render(0.0));
        p.set_command_status_pulse(true, 1_000);
        assert_eq!(p.command_status_pulse_started_ms(), Some(1_000));
        assert!(p.should_render(1.0), "enabling the pulse did not wake it");
        assert_eq!(p.cadence(1.02), Cadence::Idle, "pulse exceeded 30 FPS");
        assert_eq!(
            p.cadence(1.034),
            Cadence::Active,
            "next smooth-pulse frame was not scheduled"
        );
        assert!(p.should_render(1.034));
        p.set_command_status_pulse(true, 2_000);
        assert_eq!(
            p.command_status_pulse_started_ms(),
            Some(1_000),
            "ordinary frames restarted the smooth phase"
        );

        p.set_command_status_pulse(false, 1_035);
        assert!(p.should_render(1.035), "static alpha was not presented");
        assert_eq!(p.cadence(1.1), Cadence::Idle);
        p.set_command_status_pulse(true, 3_000);
        assert_eq!(
            p.command_status_pulse_started_ms(),
            Some(3_000),
            "a resumed pulse kept its stale phase"
        );
    }

    #[test]
    fn command_status_pulse_never_wakes_an_occluded_window() {
        let mut p = Pacer::new();
        p.should_render(0.0);
        p.set_command_status_pulse(true, 1_000);
        p.should_render(1.0);
        p.set_occluded(true);
        assert_eq!(p.cadence(2.0), Cadence::Suspended);
    }

    #[test]
    fn resigning_key_presents_one_static_pulse_frame_before_suspending() {
        let mut p = Pacer::new();
        p.should_render(0.0);
        p.set_command_status_pulse(true, 1_000);
        p.should_render(1.0);

        p.set_key(false);
        p.set_command_status_pulse(false, 1_100);
        assert!(
            p.should_render(1.1),
            "the last animated opacity was left frozen in the background"
        );
        assert_eq!(p.cadence(1.2), Cadence::Suspended);

        p.set_key(true);
        p.set_command_status_pulse(true, 1_200);
        assert_eq!(p.command_status_pulse_started_ms(), Some(1_200));
        assert!(p.should_render(1.2), "the smooth restart was not presented");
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

    /// Generic activity is not enough to wake a background window. Frame preparation
    /// itself can call this, so only explicit content activity may enter the low cadence.
    #[test]
    fn a_window_that_is_not_key_stays_asleep_through_later_activity() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        p.set_key(false);
        p.note_activity(2.0);
        assert_eq!(p.cadence(2.0), Cadence::Suspended);
    }

    #[test]
    fn changed_content_in_a_visible_background_window_is_rate_limited() {
        let mut p = Pacer::new();
        p.should_render(1.0);
        p.set_key(false);

        p.note_content_activity(2.0);
        assert!(
            p.should_render(2.0),
            "the first changed batch was not shown"
        );

        p.note_content_activity(2.01);
        assert_eq!(
            p.cadence(2.01),
            Cadence::Suspended,
            "a second batch ignored the background ceiling"
        );
        assert_eq!(p.cadence(2.049), Cadence::Suspended);
        assert!(
            p.should_render(2.051),
            "the coalesced batch did not land at 20 Hz"
        );
        assert_eq!(
            p.cadence(2.102),
            Cadence::Suspended,
            "an unchanged background window kept drawing"
        );
    }

    #[test]
    fn a_background_animation_gets_a_final_resting_frame() {
        let mut p = Pacer::new();
        p.should_render(1.0);
        p.set_key(false);
        p.note_content_activity(2.0);
        p.note_animation(2.0, 0.12);

        assert!(p.should_render(2.0));
        assert!(p.should_render(2.051));
        assert!(p.should_render(2.102));
        assert!(
            p.should_render(2.153),
            "the animation froze before its resting state"
        );
        assert_eq!(p.cadence(2.204), Cadence::Suspended);
    }

    #[test]
    fn disabling_energy_saving_keeps_every_visible_complete_window_active() {
        let mut p = Pacer::new();
        p.should_render(1.0);
        p.set_key(false);
        p.set_energy_saving(false);

        for now in [2.0, 10.0, 100.0] {
            assert!(p.should_render(now), "visible window slept at {now}");
        }

        p.set_sync_block(true);
        assert_eq!(p.cadence(101.0), Cadence::Held);
        p.set_sync_block(false);
        p.set_occluded(true);
        assert_eq!(p.cadence(101.0), Cadence::Suspended);
    }

    /// The pointer itself is exempt from the sleep the previous test locks in — a
    /// scroll or click on the window the mouse is actually over must render even
    /// though the window is not key, for exactly as long as the pointer keeps
    /// touching it. This is the hover-scroll AppKit already delivers events for.
    #[test]
    fn direct_input_wakes_an_unfocused_window_for_as_long_as_it_is_touched() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        p.set_key(false);
        p.should_render(1.0);
        assert_eq!(
            p.cadence(2.0),
            Cadence::Suspended,
            "asleep behind another app"
        );

        p.note_input_activity(2.0);
        assert_eq!(
            p.cadence(2.0),
            Cadence::Active,
            "the pointer just touched it"
        );
        assert!(p.should_render(2.0));
        assert_eq!(
            p.cadence(2.1),
            Cadence::Active,
            "inside the input idle window"
        );
        assert_eq!(p.cadence(2.5), Cadence::Suspended, "past it, asleep again");
    }

    /// The wake is bounded by the gesture, not extended by the frames it buys.
    /// `apply_scroll` once emitted generic activity on every prepared frame. Reproduce
    /// that former caller behaviour here as the hostile case: the `!key` branch still
    /// has to honour `input_last_activity`, or one scroll would render forever instead
    /// of for one `IDLE_AFTER` window.
    #[test]
    fn one_scroll_on_an_unfocused_window_buys_a_bounded_number_of_frames() {
        let mut p = Pacer::new();
        p.should_render(0.0);
        p.set_key(false);
        p.should_render(0.0);
        let (mut now, mut submitted, mut last) = (1.0, 0, 0.0);
        p.note_input_activity(now);
        for _ in 0..600 {
            now += 1.0 / 120.0;
            if p.should_render(now) {
                submitted += 1;
                last = now;
                p.note_activity(now); // what drawing the frame itself does
            }
        }
        assert!(
            (47..=49).contains(&submitted),
            "unbounded wake: {submitted} frames"
        );
        assert!(last - 1.0 <= IDLE_AFTER + 1.0 / 120.0);
        assert_eq!(p.cadence(now), Cadence::Suspended);
    }

    #[test]
    fn a_bounded_pointer_animation_finishes_in_an_unfocused_window_then_sleeps() {
        let mut p = Pacer::new();
        p.should_render(0.0);
        p.set_key(false);
        p.should_render(0.0);
        p.note_input_activity(1.0);

        // Model a 600 ms boundary exit refreshed once per 60 Hz frame. Fifty
        // milliseconds is longer than either a 60 Hz tick or the background frame cap,
        // so the endpoint cannot fall through a cadence crack.
        for frame in 0..=36 {
            let now = 1.0 + f64::from(frame) / 60.0;
            assert_eq!(p.cadence(now), Cadence::Active, "frame {frame} slept");
            assert!(p.should_render(now));
            if frame < 36 {
                p.note_input_animation(now, 0.050);
            }
        }

        assert_eq!(p.cadence(1.66), Cadence::Suspended);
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
mod synchronized_output {
    use super::*;

    /// The mode's whole job: a program mid-redraw gets no frames.
    #[test]
    fn a_held_pane_submits_nothing_however_dirty_it_is() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.set_sync_block(true);
        assert_eq!(p.cadence(1.0), Cadence::Held);
        assert!(!p.should_render(1.0));
    }

    /// **Trap 1.** `should_render` clears `dirty` and `owed` as a side effect of
    /// returning true. A gate that ran after that clearing would eat the very rows the
    /// block was assembling: they would be marked drawn without ever being drawn, and
    /// closing the block would present nothing. Holding the gate inside `cadence` puts
    /// it strictly before the clearing, so the dirt survives the block.
    #[test]
    fn a_block_holds_the_dirty_flag_rather_than_eating_it() {
        let mut p = Pacer::new();
        p.set_sync_block(true);
        p.note_activity(1.0);
        for tick in 0..8 {
            assert!(
                !p.should_render(1.0 + f64::from(tick) * 0.008),
                "presented inside the block"
            );
        }

        p.set_sync_block(false);
        assert!(
            p.should_render(1.1),
            "the rows assembled during the block were never presented"
        );
    }

    /// **Trap 3.** Closing the block presents on the spot rather than waiting for the
    /// next thing to mark the pane dirty — the assembled frame is the one the mode
    /// exists to deliver, and making it wait adds latency to exactly that redraw.
    #[test]
    fn closing_a_block_presents_immediately_even_long_past_the_idle_window() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.set_sync_block(true);
        p.should_render(1.0);

        // Far beyond IDLE_AFTER: without the surviving dirty flag this pane would be
        // Idle and the redraw would sit unseen until the next keystroke.
        p.set_sync_block(false);
        assert_eq!(p.cadence(9.0), Cadence::Active);
        assert!(p.should_render(9.0));
        assert_eq!(p.cadence(9.0), Cadence::Idle, "and only the one frame");
    }

    /// Occlusion still beats the mode. A held pane and an invisible one both submit
    /// nothing; what matters is that leaving the block does not resurrect a frame for a
    /// window with nowhere to put it.
    #[test]
    fn occlusion_outranks_a_block_in_both_directions() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.set_occluded(true);
        p.set_sync_block(true);
        assert_eq!(p.cadence(1.0), Cadence::Suspended);
        p.set_sync_block(false);
        assert_eq!(p.cadence(1.0), Cadence::Suspended);
    }

    /// A block opens, and the pane must still be *awake* at the deadline to notice the
    /// block went stale — see `SyncGate` for why the wake is armed rather than merely
    /// tested. `note_animation` is the primitive that does it.
    #[test]
    fn arming_the_timeout_keeps_the_pane_awake_to_the_deadline() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        p.note_animation(1.0, SYNC_TIMEOUT);
        p.set_sync_block(true);
        assert!(!p.should_render(1.0 + SYNC_TIMEOUT / 2.0));

        // The gate expires and stands down; the pane is still Active, so the withheld
        // content reaches the glass on this tick rather than at the next keystroke.
        p.set_sync_block(false);
        assert_eq!(p.cadence(1.0 + SYNC_TIMEOUT), Cadence::Active);
    }

    // --- the gate's arithmetic, which is all of the timeout logic ---

    #[test]
    fn no_mode_no_gate() {
        let mut g = SyncGate::default();
        for t in [0.0, 1.0, 500.0] {
            let d = g.update(t, false);
            assert!(!d.suppress && d.arm.is_none() && !d.expired);
        }
    }

    #[test]
    fn opening_a_block_suppresses_and_arms_exactly_once() {
        let mut g = SyncGate::default();
        let open = g.update(10.0, true);
        assert!(open.suppress);
        assert_eq!(
            open.arm,
            Some(SYNC_TIMEOUT),
            "the wake is armed on the edge"
        );

        let holding = g.update(10.008, true);
        assert!(holding.suppress);
        assert_eq!(holding.arm, None, "re-arming every tick would never expire");
    }

    #[test]
    fn closing_a_block_releases_the_gate() {
        let mut g = SyncGate::default();
        g.update(10.0, true);
        let closed = g.update(10.05, false);
        assert!(!closed.suppress);
        assert!(!closed.expired, "closed on request is not a timeout");

        // A second block is a second deadline, not a continuation of the first.
        assert_eq!(g.update(10.06, true).arm, Some(SYNC_TIMEOUT));
        assert!(g.update(10.06 + SYNC_TIMEOUT - 0.001, true).suppress);
    }

    /// The timeout, and the reason it is not optional: a program that opens a block and
    /// dies holds the screen with no one left to release it. Presenting whatever is
    /// assembled is strictly better than a terminal frozen forever.
    #[test]
    fn a_block_nobody_closes_expires_and_presents() {
        let mut g = SyncGate::default();
        g.update(10.0, true);
        assert!(g.update(10.0 + SYNC_TIMEOUT - 0.001, true).suppress);

        let out = g.update(10.0 + SYNC_TIMEOUT, true);
        assert!(!out.suppress, "the frame must reach the glass");
        assert!(out.expired, "and the mode bit must be told it lost");
    }

    /// A timed-out block is *closed*, not merely overridden. The mode bit is the
    /// terminal's answer to DECRQM, and answering "set" while presenting normally would
    /// be a lie; it also means the gate cannot re-suppress on the next tick.
    #[test]
    fn an_expired_block_does_not_re_arm_itself() {
        let mut g = SyncGate::default();
        g.update(10.0, true);
        assert!(g.update(10.0 + SYNC_TIMEOUT, true).expired);

        // The renderer clears the model bit, so the next tick sees it reset. Even if it
        // did not — a session dropped mid-block, say — a fresh deadline must not start.
        let after = g.update(10.0 + SYNC_TIMEOUT + 0.008, false);
        assert!(!after.suppress && after.arm.is_none());
    }

    /// A program that re-opens after a timeout gets a genuinely new block: the timeout
    /// is a giving-up, not a permanent ban on the mode.
    #[test]
    fn a_program_that_reopens_after_a_timeout_is_believed_again() {
        let mut g = SyncGate::default();
        g.update(10.0, true);
        g.update(10.0 + SYNC_TIMEOUT, true);
        g.update(10.2, false); // the renderer's force-close lands
        let reopened = g.update(10.3, true);
        assert!(reopened.suppress);
        assert_eq!(reopened.arm, Some(SYNC_TIMEOUT));
    }

    /// The timeout has to sit under the pacer's own idle threshold, or arming the wake
    /// would itself keep an idle terminal rendering. The invariant is a `const` assertion
    /// beside [`SYNC_TIMEOUT`]; what this checks is the *consequence* — that a block
    /// leaves the pane's wakefulness exactly where the opening write had already put it.
    #[test]
    fn the_timeout_costs_no_wakefulness_the_pty_write_had_not_already_bought() {
        let mut armed = Pacer::new();
        let mut plain = Pacer::new();
        armed.note_activity(1.0);
        plain.note_activity(1.0);
        armed.note_animation(1.0, SYNC_TIMEOUT);

        // Past the block, out to the far side of the idle window: the pane that held a
        // block goes to sleep at the same instant as the pane that did not.
        for t in [1.0 + SYNC_TIMEOUT, 1.3, IDLE_AFTER + 1.0, 2.0] {
            assert_eq!(
                armed.cadence(t),
                plain.cadence(t),
                "the armed wake outlived the write's own activity window at t={t}"
            );
        }
    }
}

/// The whole `?2026` path, from escape bytes to the present decision, with no GPU.
///
/// `Renderer::poll_session` is three lines of glue over these three types — parse, gate,
/// pace — and every one of them is reachable without a Metal device or a pty. Composing
/// the real `Term` here rather than a bool means the tests below break if the parser and
/// the gate ever disagree about what an open block is.
#[cfg(test)]
mod end_to_end {
    use super::*;
    use mt_core::Term;

    /// One display-link tick, in the order `poll_session` runs it: feed the parser, read
    /// the mode, gate, pace. Returns whether the pane presented.
    fn tick(
        term: &mut Term,
        gate: &mut SyncGate,
        pacer: &mut Pacer,
        now: f64,
        bytes: &str,
    ) -> bool {
        if !bytes.is_empty() {
            term.advance(bytes.as_bytes(), (now * 1000.0) as u32);
            pacer.note_activity(now);
        }
        let decision = gate.update(now, term.state.synchronized_output());
        pacer.set_sync_block(decision.suppress);
        if let Some(timeout) = decision.arm {
            pacer.note_animation(now, timeout);
        }
        if decision.expired {
            term.state.end_synchronized_output();
        }
        pacer.should_render(now)
    }

    const TICK: f64 = 1.0 / 120.0;

    /// The redraw the mode exists for: neovim writes a screen over several pty reads and
    /// the user sees one frame, not five half-drawn ones.
    #[test]
    fn a_bracketed_redraw_presents_once_at_the_close() {
        let (mut term, mut gate, mut pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());
        let mut t = 1.0;
        assert!(tick(&mut term, &mut gate, &mut pacer, t, ""), "clean start");

        t += TICK;
        assert!(!tick(&mut term, &mut gate, &mut pacer, t, "\x1b[?2026h"));
        for chunk in ["row one", "\r\nrow two", "\r\nrow three", "\r\nrow four"] {
            t += TICK;
            assert!(
                !tick(&mut term, &mut gate, &mut pacer, t, chunk),
                "presented a half-drawn screen at t={t}"
            );
        }

        t += TICK;
        assert!(
            tick(&mut term, &mut gate, &mut pacer, t, "\x1b[?2026l"),
            "the assembled frame must go out on the closing tick, not the next one"
        );
    }

    /// The saving, counted: the same five writes, bracketed and not.
    ///
    /// This is the mode's entire purpose expressed as a number — five presents of a
    /// screen in mid-assembly become one of the finished screen. It is also the shape of
    /// the evidence a real run produces, where the counter is `submitted`.
    #[test]
    fn bracketing_a_redraw_turns_five_torn_frames_into_one_whole_one() {
        let writes = [
            "row one",
            "\r\nrow two",
            "\r\nrow three",
            "\r\nrow four",
            "\r\nrow five",
        ];
        let count = |bracket: bool| {
            let (mut term, mut gate, mut pacer) =
                (Term::new(80, 24), SyncGate::default(), Pacer::new());
            let mut t = 1.0;
            let mut presented = 0;
            if bracket {
                t += TICK;
                tick(&mut term, &mut gate, &mut pacer, t, "\x1b[?2026h");
            }
            for chunk in writes {
                t += TICK;
                presented += u32::from(tick(&mut term, &mut gate, &mut pacer, t, chunk));
            }
            if bracket {
                t += TICK;
                presented += u32::from(tick(&mut term, &mut gate, &mut pacer, t, "\x1b[?2026l"));
            }
            presented
        };
        assert_eq!(count(false), 5, "unbracketed, every write is its own frame");
        assert_eq!(
            count(true),
            1,
            "bracketed, the user sees the finished screen"
        );
    }

    /// The resize monster from the Codex and Neovim recordings: a TUI clears the old
    /// layout, then writes the replacement box a few rows at a time. A live-resize
    /// drawable used to bypass `Pacer::should_render`, so the clear and every partial
    /// border became a visible frame even though the program held `?2026` throughout.
    #[test]
    fn live_resize_holds_the_erase_and_partial_box_until_the_complete_frame() {
        let (mut term, mut gate, mut pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());
        let mut t = 1.0;

        for (stage, bytes) in [
            ("erase", "\x1b[?2026h\x1b[2J\x1b[H"),
            ("old top", "╭────────────────────╮"),
            ("new top", "\x1b[8;1H╭────────────────────╮"),
            ("body", "\x1b[9;1H│ complete TUI frame │"),
            ("bottom", "\x1b[10;1H╰────────────────────╯"),
        ] {
            t += TICK;
            assert!(
                !tick(&mut term, &mut gate, &mut pacer, t, bytes),
                "live resize presented the {stage} stage instead of holding it"
            );
        }

        t += TICK;
        assert!(
            tick(&mut term, &mut gate, &mut pacer, t, "\x1b[?2026l"),
            "the completed resized frame was not presented at the close"
        );
    }

    /// A pane outside a block must pay nothing for the mode existing.
    ///
    /// Not a micro-benchmark — the claim is structural. `SyncGate::update` on a clear bit
    /// takes one branch and returns the same verdict forever, so the pacer's decisions are
    /// bit-identical to a build without the gate. Anything that leaked state across ticks
    /// would show up here as a diverging present pattern.
    #[test]
    fn a_pane_that_never_uses_the_mode_paces_exactly_as_it_did_before() {
        let (mut term, mut gate, mut pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());
        let mut plain = Pacer::new();
        let mut t = 1.0;
        for step in 0..200 {
            t += TICK;
            let bytes = if step % 7 == 0 { "output\r\n" } else { "" };
            if !bytes.is_empty() {
                plain.note_activity(t);
            }
            assert_eq!(
                tick(&mut term, &mut gate, &mut pacer, t, bytes),
                plain.should_render(t),
                "the gate changed a decision for a pane with no block, at t={t}"
            );
        }
    }

    /// **Trap 2.** A child that opens a block and dies holds the screen. The deadline is
    /// what breaks the grip — and the pane has to be awake to notice, which is why the
    /// open arms a wake rather than trusting something else to arrive.
    #[test]
    fn a_child_that_dies_mid_block_gets_its_screen_back_at_the_deadline() {
        let (mut term, mut gate, mut pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());
        let open = 1.0;
        assert!(!tick(
            &mut term,
            &mut gate,
            &mut pacer,
            open,
            "\x1b[?2026h half a screen"
        ));

        // Nothing more ever arrives: no bytes, no input, no animation of our own.
        let mut t = open;
        let mut presented = 0;
        while t < open + SYNC_TIMEOUT - TICK {
            t += TICK;
            if tick(&mut term, &mut gate, &mut pacer, t, "") {
                presented += 1;
            }
        }
        assert_eq!(presented, 0, "the dead block was released early");
        assert_eq!(pacer.cadence(t), Cadence::Held, "still holding, correctly");

        t += TICK * 2.0;
        assert!(
            tick(&mut term, &mut gate, &mut pacer, t, ""),
            "a terminal frozen by a dead program is worse than the tear it avoided"
        );
        assert!(
            !term.state.synchronized_output(),
            "a spent block must read as closed — DECRQM answers off this bit"
        );
        assert_ne!(pacer.cadence(t), Cadence::Held, "and the pane is free");
    }

    /// The late `l` from a program that was merely slow, not dead, must not wedge
    /// anything: the block it names is long gone.
    #[test]
    fn a_close_arriving_after_the_timeout_is_harmless() {
        let (mut term, mut gate, mut pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());
        tick(&mut term, &mut gate, &mut pacer, 1.0, "\x1b[?2026h rows");
        let t = 1.0 + SYNC_TIMEOUT + TICK;
        assert!(
            tick(&mut term, &mut gate, &mut pacer, t, ""),
            "timeout presents"
        );

        // The `l` lands on an already-clear bit and the writes beside it draw normally:
        // the pane is back under ordinary pacing, with no second block invented for it.
        assert!(
            tick(
                &mut term,
                &mut gate,
                &mut pacer,
                t + TICK,
                "\x1b[?2026l more"
            ),
            "the late close left the pane stuck"
        );
        assert_ne!(pacer.cadence(t + TICK), Cadence::Held);
    }

    /// RIS is what `reset` sends at a wedged terminal, and a block left open is the
    /// wedge. It must release the pane on the spot rather than after the timeout.
    #[test]
    fn a_reset_releases_the_pane_without_waiting_for_the_deadline() {
        let (mut term, mut gate, mut pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());
        assert!(!tick(
            &mut term,
            &mut gate,
            &mut pacer,
            1.0,
            "\x1b[?2026h junk"
        ));
        assert!(
            tick(&mut term, &mut gate, &mut pacer, 1.0 + TICK, "\x1bc"),
            "RIS must present immediately"
        );
    }

    /// Per-pane isolation: the gate and the pacer are both per-pane, and the mode bit
    /// lives in the pane's own `Term`. A split holding a block cannot stall its
    /// neighbour, which shares only the GPU context.
    #[test]
    fn a_block_in_one_pane_does_not_stall_the_pane_beside_it() {
        let (mut held, mut held_gate, mut held_pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());
        let (mut free, mut free_gate, mut free_pacer) =
            (Term::new(80, 24), SyncGate::default(), Pacer::new());

        assert!(!tick(
            &mut held,
            &mut held_gate,
            &mut held_pacer,
            1.0,
            "\x1b[?2026h vim"
        ));
        assert!(
            tick(&mut free, &mut free_gate, &mut free_pacer, 1.0, "tail -f"),
            "the neighbour pane is drawing its own output"
        );
        assert_eq!(held_pacer.cadence(1.0), Cadence::Held);
        assert_ne!(free_pacer.cadence(1.0), Cadence::Held);
    }
}

#[cfg(test)]
mod idle_regression {
    use super::*;

    /// An idle terminal must submit **no** frames, and a scheduled blink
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

    /// SGR 5 is the second unbounded schedule, and it has to buy frames on the same terms
    /// as the caret's: a terminal with no blinking cell on screen still reaches zero.
    #[test]
    fn a_blinking_cell_buys_frames_only_while_it_is_on_screen() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        assert_eq!(p.cadence(2.0), Cadence::Idle, "no blinking cell, no frames");

        p.set_next_cell_blink(Some(2.5));
        assert_eq!(p.cadence(2.4), Cadence::Idle, "woke early");
        assert_eq!(p.cadence(2.5), Cadence::Active, "missed the transition");
        p.should_render(2.5);

        // The blinking cell scrolls off: the schedule goes with it, rather than keeping
        // the window awake for text nobody can see.
        p.set_next_cell_blink(None);
        for t in [2.6, 10.0, 10_000.0] {
            assert_eq!(p.cadence(t), Cadence::Idle, "woke at t={t} for nothing");
        }
    }

    /// The caret stops blinking after ten idle seconds and SGR 5 does not. One slot for
    /// both meant whichever was written second silenced the other — the caret's `None`
    /// would have taken the blinking text with it.
    #[test]
    fn the_caret_and_a_blinking_cell_keep_separate_schedules() {
        let mut p = Pacer::new();
        p.note_activity(1.0);
        p.should_render(1.0);
        p.set_next_cell_blink(Some(3.0));
        p.set_next_blink(None);
        assert_eq!(
            p.cadence(3.0),
            Cadence::Active,
            "the caret giving up took the blinking cell's frames with it"
        );

        p.should_render(3.0);
        p.set_next_cell_blink(None);
        p.set_next_blink(Some(4.0));
        assert_eq!(p.cadence(4.0), Cadence::Active, "and the reverse");
    }
}
