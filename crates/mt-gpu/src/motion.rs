//! The animation clock and the cursor.
//!
//! Two clocks, deliberately (spec §4.5):
//!
//! - `time_ms`, a `u32` of milliseconds, for cell `age`. `f32` seconds would lose ~1.2 ms
//!   of resolution after 2.7 hours and ~12 ms after a day, against an 8 ms per-column
//!   stagger. Wrapping `u32` subtraction is exact for 49 days.
//! - Pre-reduced *phases* for the unbounded animators (cursor blink, gutter breath),
//!   computed in `f64` on the CPU. Passing a large `f32` time and taking `sin` of it in
//!   the shader drifts and then jumps when the value is rebased; a phase never does.

/// EFFECTS §8: `sin(time / 0.290) > -0.35`, roughly a 1.8 s period with a longer
/// on-phase than off.
const BLINK_PERIOD: f64 = std::f64::consts::TAU * 0.290;
/// EFFECTS §5: the running-block gutter breath, ~3.3 s.
const BREATH_PERIOD: f64 = std::f64::consts::TAU * 0.300;
/// EFFECTS §8: blink is suppressed for this long after the last keystroke, so the
/// cursor is solid while typing.
const BLINK_SUPPRESS: f64 = 0.500;
/// EFFECTS §8: `cursor.pos += (target - pos) * min(1, dt * 26)`, ~40 ms to settle.
const CURSOR_EASE_RATE: f64 = 26.0;

pub struct Clock {
    epoch: f64,
    now: f64,
}

impl Clock {
    pub fn new(now: f64) -> Self {
        Self { epoch: now, now }
    }

    pub fn tick(&mut self, now: f64) {
        self.now = now;
    }

    pub fn now(&self) -> f64 {
        self.now
    }

    /// Milliseconds since the epoch, as the shader sees them.
    pub fn time_ms(&self) -> u32 {
        ((self.now - self.epoch) * 1000.0).max(0.0) as u32
    }

    /// Seconds since the epoch reduced mod 1024, for the 25 Hz scramble pick.
    ///
    /// A discontinuity every 17 minutes is invisible here by construction: the pick is
    /// a hash of the step index, so a jump just selects a different random glyph during
    /// a 40 ms window.
    pub fn scramble_time(&self) -> f32 {
        ((self.now - self.epoch) % 1024.0) as f32
    }

    pub fn blink_phase(&self) -> f32 {
        (((self.now - self.epoch) / BLINK_PERIOD).fract()) as f32
    }

    pub fn breath_phase(&self) -> f32 {
        (((self.now - self.epoch) / BREATH_PERIOD).fract()) as f32
    }
}

/// The caret. Interpolates between cells instead of teleporting (EFFECTS §8).
pub struct Cursor {
    /// Current position in cells, fractional.
    pos: [f64; 2],
    target: [u16; 2],
    last_keystroke: f64,
    visible: bool,
    /// When false, the caret snaps rather than eases.
    easing: bool,
}

impl Default for Cursor {
    fn default() -> Self {
        Self::new()
    }
}

impl Cursor {
    pub fn new() -> Self {
        Self {
            pos: [0.0, 0.0],
            target: [0, 0],
            last_keystroke: f64::NEG_INFINITY,
            visible: true,
            easing: true,
        }
    }

    pub fn set_easing(&mut self, easing: bool) {
        self.easing = easing;
    }

    pub fn move_to(&mut self, col: u16, row: u16) {
        self.target = [col, row];
    }

    pub fn note_keystroke(&mut self, now: f64) {
        self.last_keystroke = now;
    }

    /// Advances the ease and the blink. `dt` is clamped by the caller.
    pub fn update(&mut self, now: f64, dt: f64, blink_phase: f32, blink_enabled: bool) {
        let k = if self.easing {
            (dt * CURSOR_EASE_RATE).min(1.0)
        } else {
            1.0
        };
        for axis in 0..2 {
            let target = f64::from(self.target[axis]);
            self.pos[axis] += (target - self.pos[axis]) * k;
            if (target - self.pos[axis]).abs() < 0.002 {
                self.pos[axis] = target;
            }
        }

        self.visible = if !blink_enabled {
            true
        } else if now - self.last_keystroke < BLINK_SUPPRESS {
            // Solid while typing.
            true
        } else {
            (f64::from(blink_phase) * std::f64::consts::TAU).sin() > -0.35
        };
    }

    pub fn position(&self) -> [f64; 2] {
        self.pos
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The next instant the blink flips, so an otherwise idle terminal can schedule a
    /// frame for it instead of rendering continuously (RENDERER §1).
    pub fn next_blink_transition(&self, now: f64) -> f64 {
        if now - self.last_keystroke < BLINK_SUPPRESS {
            self.last_keystroke + BLINK_SUPPRESS
        } else {
            now + 0.05
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_ms_starts_at_zero_and_advances() {
        let mut c = Clock::new(100.0);
        assert_eq!(c.time_ms(), 0);
        c.tick(100.5);
        assert_eq!(c.time_ms(), 500);
        c.tick(102.0);
        assert_eq!(c.time_ms(), 2000);
    }

    #[test]
    fn scramble_time_stays_small_forever() {
        let mut c = Clock::new(0.0);
        // Two days of uptime.
        c.tick(172_800.0);
        let t = c.scramble_time();
        assert!(
            (0.0..1024.0).contains(&t),
            "scramble time {t} escaped the reduction window"
        );
        // And it must still have sub-40ms resolution, which a raw f32 of 172800 would
        // not: f32 ULP at 172800 is ~0.015625 s.
        assert!(t.to_bits() != (t + 0.001).to_bits(), "lost millisecond resolution");
    }

    #[test]
    fn phases_stay_in_range_across_long_uptime() {
        let mut c = Clock::new(0.0);
        for t in [0.0, 1.0, 3600.0, 86_400.0, 172_800.0] {
            c.tick(t);
            let b = c.blink_phase();
            let r = c.breath_phase();
            assert!((0.0..1.0).contains(&b), "blink phase {b} at t={t}");
            assert!((0.0..1.0).contains(&r), "breath phase {r} at t={t}");
        }
    }

    #[test]
    fn the_cursor_eases_towards_its_target_and_settles_exactly() {
        let mut c = Cursor::new();
        c.move_to(10, 5);
        // ~40 ms to settle at 26/s; step 60 Hz frames.
        for i in 0..30 {
            c.update(f64::from(i) / 60.0, 1.0 / 60.0, 0.0, false);
        }
        assert_eq!(c.position(), [10.0, 5.0], "cursor did not settle exactly");
    }

    #[test]
    fn the_cursor_is_still_moving_one_frame_in() {
        let mut c = Cursor::new();
        c.move_to(10, 0);
        c.update(0.0, 1.0 / 60.0, 0.0, false);
        let x = c.position()[0];
        assert!(x > 0.0 && x < 10.0, "expected mid-flight, got {x}");
    }

    #[test]
    fn easing_off_snaps() {
        let mut c = Cursor::new();
        c.set_easing(false);
        c.move_to(10, 5);
        c.update(0.0, 1.0 / 60.0, 0.0, false);
        assert_eq!(c.position(), [10.0, 5.0]);
    }

    #[test]
    fn the_cursor_stays_solid_while_typing() {
        let mut c = Cursor::new();
        c.note_keystroke(100.0);
        // A blink phase that would otherwise hide the caret.
        let hidden_phase = 0.75_f32;
        c.update(100.1, 0.016, hidden_phase, true);
        assert!(c.visible(), "caret blinked within 500 ms of a keystroke");
        c.update(100.9, 0.016, hidden_phase, true);
        assert!(!c.visible(), "caret should resume blinking after 500 ms");
    }

    #[test]
    fn reduce_motion_keeps_the_caret_solid() {
        let mut c = Cursor::new();
        c.update(1000.0, 0.016, 0.75, false);
        assert!(c.visible());
    }
}
