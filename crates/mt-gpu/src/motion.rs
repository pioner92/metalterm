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
        // f64→u32 saturates in Rust, which froze every cell's age after 49.7 days.
        // Convert through u64 so the final narrowing cast deliberately wraps; shader
        // age uses wrapping u32 subtraction as designed.
        (((self.now - self.epoch) * 1000.0).max(0.0) as u64) as u32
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

/// Caret shape.
///
/// EFFECTS §8 specifies a filled block and calls bar and underline "a settings
/// concern". This is that setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    Block,
    #[default]
    Bar,
    Underline,
}

impl CursorShape {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "block" => Some(Self::Block),
            "bar" | "beam" => Some(Self::Bar),
            "underline" | "under" => Some(Self::Underline),
            _ => None,
        }
    }

    /// The caret rect within a cell, in device pixels relative to the cell's top-left.
    ///
    /// The vertical span is the **glyph box** — baseline minus ascent, down to baseline
    /// plus descent — not a fraction of the cell.
    ///
    /// EFFECTS §8 gives `cellHeight · 0.86` sitting `cellHeight · 0.22` down. Those are
    /// cell fractions, and they do not land on the text: at 15 pt the ascender starts
    /// around 0.09 of the cell, so a caret at 0.22 hangs visibly below the line it is
    /// marking. Font metrics put it exactly over the glyphs at every size.
    pub fn rect(self, m: CellMetrics, thickness: f64) -> ([f64; 2], [f64; 2]) {
        let top = (m.baseline - m.ascent).max(0.0);
        let height = (m.ascent + m.descent).min(m.cell_h - top).max(thickness);
        match self {
            Self::Block => ([0.0, top], [m.cell_w, height]),
            Self::Bar => ([0.0, top], [thickness, height]),
            Self::Underline => ([0.0, top + height - thickness], [m.cell_w, thickness]),
        }
    }
}

/// The vertical metrics a caret needs, in device pixels.
#[derive(Debug, Clone, Copy)]
pub struct CellMetrics {
    pub cell_w: f64,
    pub cell_h: f64,
    /// Distance from the cell top to the baseline.
    pub baseline: f64,
    pub ascent: f64,
    pub descent: f64,
}

/// Caret thickness for the bar and underline shapes, in points.
///
/// 2 pt matches the block gutter in DESIGN_TOKENS §3 — the design's one existing
/// thin-vertical-mark weight, so the caret reads as part of the same system.
pub const CURSOR_THICKNESS_POINTS: f64 = 2.0;

/// The caret. Interpolates between cells instead of teleporting (EFFECTS §8).
pub struct Cursor {
    /// Current position in cells, fractional.
    pos: [f64; 2],
    /// The clock epoch the blink phase is measured from.
    epoch: f64,
    /// False when the terminal has hidden the caret (DECTCEM) — nothing to wake for.
    blinks: bool,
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
            epoch: 0.0,
            blinks: true,
            target: [0, 0],
            last_keystroke: f64::NEG_INFINITY,
            visible: true,
            easing: true,
        }
    }

    pub fn set_easing(&mut self, easing: bool) {
        self.easing = easing;
    }

    /// The clock epoch, so blink transitions can be predicted rather than polled.
    pub fn set_epoch(&mut self, epoch: f64) {
        self.epoch = epoch;
    }

    /// Whether the terminal wants a caret at all.
    pub fn set_blinks(&mut self, blinks: bool) {
        self.blinks = blinks;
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

    /// The next instant the blink flips, or `None` when it never will.
    ///
    /// This is what lets an idle terminal submit no frames at all (RENDERER §1): the
    /// pacer sleeps until the transition instead of polling. Returning a small fixed
    /// delay here — as an earlier draft did — schedules a wake every 50 ms and pins an
    /// idle terminal at ~20 fps, which defeats the whole three-state design.
    pub fn next_blink_transition(&self, now: f64, blink_enabled: bool) -> Option<f64> {
        if !blink_enabled || !self.blinks {
            return None;
        }
        if now - self.last_keystroke < BLINK_SUPPRESS {
            // Solid while typing; the next possible flip is when suppression lifts.
            return Some(self.last_keystroke + BLINK_SUPPRESS);
        }

        // `visible = sin(t / 0.290) > -0.35`, so the state flips where the sine crosses
        // -0.35 — twice per period, at these two phases.
        let a = (std::f64::consts::PI + (0.35f64).asin()) / std::f64::consts::TAU;
        let b = (std::f64::consts::TAU - (0.35f64).asin()) / std::f64::consts::TAU;

        let elapsed = now - self.epoch;
        let periods = elapsed / BLINK_PERIOD;
        let whole = periods.floor();
        let phase = periods - whole;

        let next_phase = if phase < a {
            a
        } else if phase < b {
            b
        } else {
            1.0 + a
        };
        Some(self.epoch + (whole + next_phase) * BLINK_PERIOD)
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
    fn time_ms_wraps_instead_of_freezing_after_49_days() {
        let mut c = Clock::new(0.0);
        let wrap_seconds = (f64::from(u32::MAX) + 1.0) / 1000.0;
        c.tick(wrap_seconds + 1.0);
        assert_eq!(c.time_ms(), 1000);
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
        assert!(
            t.to_bits() != (t + 0.001).to_bits(),
            "lost millisecond resolution"
        );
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

#[cfg(test)]
mod shape_tests {
    use super::*;

    const T: f64 = 4.0;

    /// Roughly JetBrains Mono at 15 pt on a 2x display.
    fn metrics() -> CellMetrics {
        CellMetrics {
            cell_w: 18.0,
            cell_h: 48.0,
            baseline: 35.0,
            ascent: 31.0,
            descent: 9.0,
        }
    }

    #[test]
    fn bar_is_the_default() {
        assert_eq!(CursorShape::default(), CursorShape::Bar);
    }

    #[test]
    fn parsing_accepts_the_common_spellings() {
        assert_eq!(CursorShape::parse("bar"), Some(CursorShape::Bar));
        assert_eq!(CursorShape::parse("beam"), Some(CursorShape::Bar));
        assert_eq!(CursorShape::parse("block"), Some(CursorShape::Block));
        assert_eq!(
            CursorShape::parse("underline"),
            Some(CursorShape::Underline)
        );
        assert_eq!(CursorShape::parse("nonsense"), None);
    }

    #[test]
    fn the_bar_is_thin_and_spans_the_glyph_box() {
        let m = metrics();
        let (offset, size) = CursorShape::Bar.rect(m, T);
        assert_eq!(size[0], T, "bar should be one thickness wide");
        assert_eq!(offset[0], 0.0, "bar sits at the cell's left edge");
        let (_, block) = CursorShape::Block.rect(m, T);
        assert_eq!(size[1], block[1], "bar and block should share a height");
    }

    /// The alignment defect: the caret must sit on the text, not below it.
    #[test]
    fn the_caret_covers_the_glyph_box_exactly() {
        let m = metrics();
        let (offset, size) = CursorShape::Bar.rect(m, T);
        // Top at the ascender, bottom at the descender.
        assert!((offset[1] - (m.baseline - m.ascent)).abs() < 1e-9);
        assert!((offset[1] + size[1] - (m.baseline + m.descent)).abs() < 1e-9);
        // And it must not overhang the cell, which the old cell-fraction rule did by 8 %.
        assert!(
            offset[1] + size[1] <= m.cell_h + 1e-9,
            "caret bottom {} overhangs the cell {}",
            offset[1] + size[1],
            m.cell_h
        );
    }

    #[test]
    fn the_block_fills_the_cell_width() {
        let (_, size) = CursorShape::Block.rect(metrics(), T);
        assert_eq!(size[0], 18.0);
    }

    #[test]
    fn the_underline_sits_at_the_bottom_of_the_glyph_box() {
        let m = metrics();
        let (b_off, b_size) = CursorShape::Block.rect(m, T);
        let (u_off, u_size) = CursorShape::Underline.rect(m, T);
        assert_eq!(u_size[0], m.cell_w, "underline spans the cell");
        assert_eq!(u_size[1], T);
        assert!((u_off[1] + u_size[1] - (b_off[1] + b_size[1])).abs() < 1e-9);
    }

    #[test]
    fn a_squashed_cell_never_yields_a_negative_or_overhanging_caret() {
        let m = CellMetrics {
            cell_w: 4.0,
            cell_h: 6.0,
            baseline: 5.0,
            ascent: 31.0,
            descent: 9.0,
        };
        for shape in [CursorShape::Block, CursorShape::Bar, CursorShape::Underline] {
            let (offset, size) = shape.rect(m, T);
            assert!(offset[1] >= 0.0, "{shape:?} starts above the cell");
            assert!(size[1] > 0.0, "{shape:?} has no height");
        }
    }
}
