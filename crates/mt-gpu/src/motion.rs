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

use crate::variants::CursorMotion;

/// The design's blink: `sin(time / 0.290) > -0.35`, roughly a 1.8 s period with a longer
/// on-phase than off.
const BLINK_PERIOD: f64 = std::f64::consts::TAU * 0.290;
/// The running-block gutter breath, ~3.3 s, by design.
const BREATH_PERIOD: f64 = std::f64::consts::TAU * 0.300;
/// The phase at which `sin(t / 0.290)` falls to -0.35, and the phase at which it comes
/// back — the two instants the blink flips, once per period each.
fn blink_edges() -> (f64, f64) {
    (
        (std::f64::consts::PI + (0.35f64).asin()) / std::f64::consts::TAU,
        (std::f64::consts::TAU - (0.35f64).asin()) / std::f64::consts::TAU,
    )
}

/// Whether SGR 5 text is drawing its ink at `now`, seconds since the renderer epoch.
///
/// The caret's waveform and the caret's period (§4.5's `fract(t / 1.82)`), free-running
/// from the epoch rather than from an origin of its own. Two unbounded blinks at
/// different rates on one screen beat against each other, and a cell has no keystroke to
/// restart its phase on the way the caret does (§5.4).
///
/// Hard on/off, like the caret: an eased edge would need frames for the length of the
/// ramp — ~36 a second on a 120 Hz display for two 150 ms fades — where the toggle needs
/// two per period. A blink is a program shouting; it is not a place to spend a battery.
#[must_use]
pub fn cell_blink_on(now: f64) -> bool {
    (now / BLINK_PERIOD * std::f64::consts::TAU).sin() > -0.35
}

/// The next instant [`cell_blink_on`] changes its answer.
///
/// Unbounded, unlike the caret's: a program that asked for SGR 5 gets a blink until it
/// says otherwise, and §5.4's idle stop is about a caret nobody is watching. What bounds
/// it instead is the cell — the pacer is only ever told about this while a blinking cell
/// is actually on screen.
#[must_use]
pub fn next_cell_blink_transition(now: f64) -> f64 {
    let (a, b) = blink_edges();
    let periods = now / BLINK_PERIOD;
    let whole = periods.floor();
    let phase = periods - whole;
    let next_phase = if phase < a {
        a
    } else if phase < b {
        b
    } else {
        1.0 + a
    };
    (whole + next_phase) * BLINK_PERIOD
}
/// By design the blink is suppressed for this long after the last keystroke, so the
/// cursor is solid while typing.
const BLINK_SUPPRESS: f64 = 0.500;
/// The design: "Stop the blink entirely … after ~10 s idle. It is a wake-up cost
/// on every frame for a caret nobody is watching."
///
/// This is the one thing that lets an unattended terminal reach **zero** wakeups:
/// `next_blink_transition` is the pacer's only unbounded schedule, so until it returns
/// `None` the app wakes ~2x/second forever.
const BLINK_IDLE_STOP: f64 = 10.0;
/// The design's ease: `cursor.pos += (target - pos) * min(1, dt * 26)`, ~40 ms to settle.
const CURSOR_EASE_RATE: f64 = 26.0;
/// The design: "Cap total travel at ~180 ms regardless of distance, or a wrap
/// across a 200-column window feels like lag."
///
/// A fixed-rate chase cannot honour that: its settle time grows with `ln(distance)`, so
/// a 200-column wrap takes ~440 ms to come within half a cell. The rate is therefore
/// derived from the distance at retarget — short hops keep the design's 26/s exactly,
/// long ones are sped up just enough to land inside the cap.
const CURSOR_TRAVEL_CAP: f64 = 0.180;
/// How close counts as arrived when sizing the rate above. Half a caret width: past this
/// the remaining error is invisible, and demanding more would speed up every long move
/// for nothing.
const CURSOR_ARRIVED: f64 = 0.05;

pub struct Clock {
    epoch: f64,
    now: f64,
}

impl Clock {
    pub fn new(now: f64) -> Self {
        Self { epoch: now, now }
    }

    pub fn tick(&mut self, now: f64) {
        // A window can briefly receive callbacks from two display links while moving
        // between screens. Their host-time samples are individually monotonic but may
        // arrive interleaved, so accepting an older sample makes every renderer age run
        // backwards. Clamp at this single clock boundary: animations may hold for one
        // callback, but can never restart or cross a visibility threshold twice.
        self.now = self.now.max(now);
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

    pub fn breath_phase(&self) -> f32 {
        (((self.now - self.epoch) / BREATH_PERIOD).fract()) as f32
    }
}

/// Caret shape.
///
/// The design specifies a filled block and calls bar and underline "a settings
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
    /// The design gives `cellHeight · 0.86` sitting `cellHeight · 0.22` down. Those are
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
/// 2 pt matches the design's block gutter — its one existing
/// thin-vertical-mark weight, so the caret reads as part of the same system.
pub const CURSOR_THICKNESS_POINTS: f64 = 2.0;

/// The caret. Interpolates between cells instead of teleporting, by design.
pub struct Cursor {
    /// Current position in cells, fractional.
    pos: [f64; 2],
    /// False when the terminal has hidden the caret (DECTCEM) — nothing to wake for.
    blinks: bool,
    target: [u16; 2],
    last_keystroke: f64,
    /// When the blink waveform last restarted. §5.4 makes this required, not cosmetic:
    /// "Reset the phase on every keystroke and every retarget. A caret that blinks off
    /// mid-type reads as dropped input." It is also what the ~10 s idle stop measures.
    blink_origin: f64,
    visible: bool,
    /// Which of the design's seven caret paths the caret takes.
    variant: CursorMotion,
    /// The design's duration multiplier. Scales the chase rate, so a longer Duration means a
    /// slower settle rather than a different curve.
    scale: f64,
    /// Cells per second, for `Squash`'s stretch and `Smear`'s trail length. Derived from
    /// the position delta, so it costs no extra state per move.
    velocity: [f64; 2],
    /// `Spring`'s velocity state. Only this variant integrates, so the others pay nothing.
    spring_vel: [f64; 2],
    /// Where the caret was when the current move began, for `Arc`'s bow and for the
    /// column-distance tests §5 makes on `Spring` and `Arc`.
    origin: [f64; 2],
    /// The trail quads handed to the renderer: position and alpha, newest last.
    trail: Vec<([f64; 2], f32)>,
    /// Where the caret has been, newest last, with the instant it was there.
    ///
    /// Time-stamped rather than one entry per frame, which is what the prototype's
    /// `hist.unshift(x)` does: at 120 Hz a per-frame ring covers half the wall time it
    /// covers at 60, so `Smear`'s trail was literally half as long on a ProMotion
    /// display — the same defect §4.6 calls out for `Phosphor` and forbids.
    history: Vec<([f64; 2], f64)>,
    /// The exponential chase's rate for the move in flight, sized so travel lands inside
    /// §4's ~180 ms cap however far it is.
    chase_rate: f64,
    /// Seconds since the current move began. `Warp` and `Beam` are keyframed rather than
    /// chased, so they need a clock the exponential variants do not.
    elapsed: f64,
    /// Set by [`Self::move_to`], consumed by the next [`Self::update`], which is the
    /// first place with a clock to restart the blink from.
    retargeted: bool,
    /// `Arc`'s visual displacement from the straight eased path.
    ///
    /// Kept separate from `pos`: feeding last frame's bow back into the next chase makes
    /// the displacement accumulate, so a declared 0.35-cell arc can drift several cells
    /// off its row before it recovers.
    arc_offset_y: f64,
}

/// The exploration's own curves for `Warp`, in closed form.
fn ease_out_quart(t: f64) -> f64 {
    let v = 1.0 - t.clamp(0.0, 1.0);
    1.0 - v * v * v * v
}

pub(crate) fn ease_in_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        let v = -2.0 * t + 2.0;
        1.0 - v * v * v / 2.0
    }
}

/// §5's spring constants: `k = 520`, `c = 30`.
const SPRING_K: f64 = 520.0;
const SPRING_C: f64 = 30.0;

/// §5: `Spring` is suppressed below a three-column jump — on a single-cell move the
/// overshoot reads as a wobble rather than as weight.
const SPRING_MIN_COLS: f64 = 3.0;

/// §5: below a six-column jump `Arc` *is* `Ease`. The threshold is the whole idea — it is
/// what makes a jump to the start of the line legible as different from a word jump.
const ARC_MIN_COLS: f64 = 6.0;

/// §5: `Squash` stretches with velocity, clamped at 1.9x for a block caret.
const SQUASH_MAX: f64 = 1.9;

/// §4.5's stretch law, `sx = min(1.9, 1 + |v| / 900)`, converted to this module's units.
///
/// The design's `v` is **points per second**; the caret is integrated in **cells**. §1.1
/// pins the reference cell at `cw = 8.4 pt`, so a cell/s is `8.4 pt/s` and the divisor
/// becomes `900 / 8.4`. The literal `0.05` this replaced was 5.4x too strong: an ordinary
/// one-column keystroke move peaks near 25 cells/s, which pinned every variant at its
/// clamp — the caret was permanently at full stretch instead of stretching with speed.
const SQUASH_PER_CELL: f64 = 8.4 / 900.0;

/// §5: a 1.9x stretched 2.5 pt bar is a line across the row, so thin carets clamp lower.
const SQUASH_MAX_THIN: f64 = 1.3;

/// §5: `Phosphor` retains the previous position at 0.86 alpha **per 16.7 ms**, not per
/// frame — otherwise the trail is half as long at 120 Hz as at 60 Hz.
const PHOSPHOR_DECAY: f32 = 0.86;
const PHOSPHOR_REFERENCE_MS: f64 = 16.7;
const PHOSPHOR_STEP: f64 = PHOSPHOR_REFERENCE_MS / 1000.0;

/// Cap on retained trail quads. §5 says eight; §4.4's transcription of the prototype
/// draws six for `Smear`, which is the one that wins where the two disagree.
pub(crate) const TRAIL_MAX: usize = 8;

/// §4.4: `ghost i (i = 0…5): x_i = history[floor((i+1) · 1.4)]` over a ring pushed once
/// per frame — so ghost `i` lags the caret by `1.4 · (i+1)` frames of the prototype's
/// 16.7 ms clock. Expressed as time, the lag is frame-rate independent.
const SMEAR_GHOSTS: usize = 6;
const SMEAR_LAG_STEP: f64 = 1.4 * PHOSPHOR_STEP;
/// §4.4: `alpha_i = min(1, |v| / 260) · (1 − i/6) · 0.55`. `260` is points per second,
/// converted to cells the same way [`SQUASH_PER_CELL`] is.
const SMEAR_FULL_SPEED_CELLS: f64 = 260.0 / 8.4;
const SMEAR_ALPHA: f32 = 0.55;

/// How much history the two trailing variants can ask for. `Smear`'s oldest ghost sits
/// `1.4 · 6` steps back and `Phosphor`'s alpha reaches 0.02 after ~24 steps.
const HISTORY_SPAN: f64 = 26.0 * PHOSPHOR_STEP;

impl Default for Cursor {
    fn default() -> Self {
        Self::new()
    }
}

impl Cursor {
    pub fn new() -> Self {
        Self {
            pos: [0.0, 0.0],
            blinks: true,
            target: [0, 0],
            last_keystroke: f64::NEG_INFINITY,
            blink_origin: 0.0,
            visible: true,
            variant: CursorMotion::Ease,
            scale: 1.0,
            velocity: [0.0, 0.0],
            spring_vel: [0.0, 0.0],
            origin: [0.0, 0.0],
            trail: Vec::new(),
            history: Vec::new(),
            chase_rate: CURSOR_EASE_RATE,
            retargeted: false,
            elapsed: 0.0,
            arc_offset_y: 0.0,
        }
    }

    pub fn set_variant(&mut self, variant: CursorMotion, scale: f64) {
        if variant != self.variant {
            // §0.4: a variant change retargets from the current value. Only the state the
            // old variant owned is dropped, so the caret never jumps on the swap.
            self.pos[1] += self.arc_offset_y;
            self.arc_offset_y = 0.0;
            self.spring_vel = [0.0, 0.0];
            self.trail.clear();
            self.history.clear();
        }
        self.variant = variant;
        self.scale = scale;
        if scale <= 0.0 {
            // Duration 0 is Snap for the whole row, including body/trail effects. Leaving
            // these live produced one last squash frame and phosphor ghosts after the
            // caret itself had already snapped.
            self.arc_offset_y = 0.0;
            self.spring_vel = [0.0, 0.0];
            self.velocity = [0.0, 0.0];
            self.trail.clear();
            self.history.clear();
        }
    }

    /// §5's two keyframed variants run on their own windows rather than on the chase.
    const WARP_LEAD: f64 = 0.170;
    const WARP_TRAIL: f64 = 0.210;
    const WARP_TRAIL_DELAY: f64 = 0.050;
    const BEAM_WINDOW: f64 = 0.200;
    /// Where `Beam`'s caret cuts from the old cell to the new.
    const BEAM_CUT: f64 = 0.35;

    /// §5 `Warp`: the two vertical edges travel independently, so the caret is briefly a
    /// parallelogram spanning where it was and where it is going.
    ///
    /// Returns `(left_column, width_in_cells)`, or `None` when this is not `Warp` or the
    /// warp has finished — in which case the caret is its own plain shape again.
    #[must_use]
    pub fn warp_span(&self) -> Option<(f64, f64)> {
        if self.variant != CursorMotion::Warp || self.scale <= 0.0 {
            return None;
        }
        let from = self.origin[0];
        let distance = f64::from(self.target[0]) - from;
        let local = self.elapsed / self.scale;
        // The leading edge runs out-quart over 170 ms; the trailing edge starts 50 ms
        // later on an in-out cubic over 210 ms. The gap between them *is* the shape.
        let lead = from + distance * ease_out_quart((local / Self::WARP_LEAD).clamp(0.0, 1.0));
        let trail = from
            + distance
                * ease_in_out_cubic(
                    ((local - Self::WARP_TRAIL_DELAY) / Self::WARP_TRAIL).clamp(0.0, 1.0),
                );
        let width = (lead - trail).abs();
        (width > 1e-4).then(|| (lead.min(trail), width))
    }

    /// §5 `Beam`: one extra instance as a leading edge, spanning the whole travel and
    /// peaking mid-flight.
    ///
    /// Returns `(left_column, width_in_cells, alpha)`.
    #[must_use]
    pub fn beam(&self) -> Option<(f64, f64, f32)> {
        if self.variant != CursorMotion::Beam || self.scale <= 0.0 {
            return None;
        }
        let p = (self.elapsed / (Self::BEAM_WINDOW * self.scale)).clamp(0.0, 1.0);
        if p >= 1.0 {
            return None;
        }
        let from = self.origin[0];
        let to = f64::from(self.target[0]);
        let width = (to - from).abs();
        (width > 1e-4).then(|| {
            (
                from.min(to),
                width,
                (std::f64::consts::PI * p).sin() as f32 * 0.75,
            )
        })
    }

    /// The caret's own alpha. `Beam` fades it out at the old cell and back in at the new;
    /// every other variant leaves it solid and lets the blink decide.
    #[must_use]
    pub fn caret_alpha(&self) -> f32 {
        if self.variant != CursorMotion::Beam || self.scale <= 0.0 {
            return 1.0;
        }
        let p = (self.elapsed / (Self::BEAM_WINDOW * self.scale)).clamp(0.0, 1.0);
        if p < Self::BEAM_CUT {
            (1.0 - p / Self::BEAM_CUT) as f32
        } else {
            ((p - Self::BEAM_CUT) / (1.0 - Self::BEAM_CUT)) as f32
        }
    }

    /// The trail quads `Smear` and `Phosphor` draw behind the caret, oldest first.
    ///
    /// Empty for every other variant, so the caller's draw loop costs nothing when the
    /// row is not on one of the two trailing paths.
    pub fn trail(&self) -> &[([f64; 2], f32)] {
        if self.scale <= 0.0 { &[] } else { &self.trail }
    }

    /// §5's `Squash`: the stretch along the direction of travel, area-preserved, so the
    /// caret thins as it lengthens. `(along, across)` as multipliers of the caret rect.
    #[must_use]
    pub fn squash(&self, thin_caret: bool) -> (f64, f64) {
        if self.variant != CursorMotion::Squash || self.scale <= 0.0 {
            return (1.0, 1.0);
        }
        let speed = self.velocity[0].abs().max(self.velocity[1].abs());
        let cap = if thin_caret {
            SQUASH_MAX_THIN
        } else {
            SQUASH_MAX
        };
        let along = (1.0 + speed * SQUASH_PER_CELL).clamp(1.0, cap);
        (along, 1.0 / along)
    }

    /// The clock epoch, so blink transitions can be predicted rather than polled.
    ///
    /// The waveform is measured from the last keystroke or retarget (§5.4); with neither
    /// yet, it starts here — a caret that came up on the process clock would spend its
    /// first frames in whatever phase that happened to be in, and could hand the user a
    /// terminal whose caret is already invisible.
    pub fn set_epoch(&mut self, epoch: f64) {
        self.blink_origin = epoch;
    }

    /// Whether the terminal wants a caret at all.
    pub fn set_blinks(&mut self, blinks: bool) {
        self.blinks = blinks;
    }

    pub fn move_to(&mut self, col: u16, row: u16) {
        if self.target != [col, row] {
            // The distance tests in §5 are measured from where this move started, not
            // from the caret's live position — mid-flight the two disagree, and using the
            // live one would make `Arc` drop to `Ease` partway through its own arc.
            // Bake Arc's current visual position into the new path. A retarget begins
            // exactly where the user saw the caret, without carrying the old bow into
            // the new move or jumping back to its hidden straight path.
            self.pos[1] += self.arc_offset_y;
            self.arc_offset_y = 0.0;
            self.origin = self.pos;
            self.elapsed = 0.0;
            self.retargeted = true;
            // §4's travel cap. `k = ln(distance / arrived) / cap` is the rate that brings
            // an exponential chase within `arrived` of its target in exactly `cap`
            // seconds; anything shorter than the design's own 26/s keeps 26/s, so
            // ordinary typing is bit-identical to what shipped.
            let distance = (f64::from(col) - self.pos[0])
                .abs()
                .max((f64::from(row) - self.pos[1]).abs());
            self.chase_rate = if distance > CURSOR_ARRIVED {
                ((distance / CURSOR_ARRIVED).ln() / CURSOR_TRAVEL_CAP).max(CURSOR_EASE_RATE)
            } else {
                CURSOR_EASE_RATE
            };
        }
        self.target = [col, row];
    }

    /// Columns this move spans, which is what §5's `Spring` and `Arc` thresholds test.
    fn jump_cols(&self) -> f64 {
        (f64::from(self.target[0]) - self.origin[0]).abs()
    }

    pub fn note_keystroke(&mut self, now: f64) {
        self.last_keystroke = now;
        // §5.4, and it is listed as required: the waveform restarts on every keystroke,
        // so the caret can never be caught mid-off-phase when suppression lifts.
        self.blink_origin = now;
    }

    /// Advances the caret path and the blink. `dt` is clamped by the caller.
    pub fn update(&mut self, now: f64, dt: f64, blink_enabled: bool) {
        if std::mem::take(&mut self.retargeted) {
            self.blink_origin = now;
        }
        let before = self.position();
        self.elapsed += dt;
        self.advance(dt);
        let after = self.position();
        if dt > 0.0 {
            for axis in 0..2 {
                self.velocity[axis] = (after[axis] - before[axis]) / dt;
            }
        }
        self.advance_trail(now);

        self.visible = if !blink_enabled {
            true
        } else if now - self.last_keystroke < BLINK_SUPPRESS {
            // Solid while typing.
            true
        } else if now - self.blink_origin >= BLINK_IDLE_STOP {
            // §5.4's idle stop. Solid, and `next_blink_transition` stops scheduling.
            true
        } else {
            ((now - self.blink_origin) / BLINK_PERIOD * std::f64::consts::TAU).sin() > -0.35
        };
    }

    /// One step of §5's chosen path.
    ///
    /// Every branch is an *exponential chase* rather than a fixed curve wherever it can
    /// be, per §5's resolved conflict: it is interruptible by construction (§0.4), costs
    /// no per-move state, and its settle time scales with distance. The 140 ms in the
    /// design is the upper bound on perceived settle, not the law.
    fn advance(&mut self, dt: f64) {
        self.arc_offset_y = 0.0;
        // §9 at 0 ms, and `Snap`: the caret is simply at the new column next frame.
        if self.variant == CursorMotion::Snap || self.scale <= 0.0 {
            self.pos = [f64::from(self.target[0]), f64::from(self.target[1])];
            self.spring_vel = [0.0, 0.0];
            return;
        }

        if self.variant == CursorMotion::Spring && self.jump_cols() >= SPRING_MIN_COLS {
            self.advance_spring(dt / self.scale.max(0.05));
            return;
        }

        // §5 `Beam`: the caret does not travel at all — it cuts from the old cell to the
        // new at 35 % of the window, and the beam covers the distance instead.
        if self.variant == CursorMotion::Beam {
            let p = (self.elapsed / (Self::BEAM_WINDOW * self.scale)).clamp(0.0, 1.0);
            let at = if p < Self::BEAM_CUT {
                self.origin
            } else {
                [f64::from(self.target[0]), f64::from(self.target[1])]
            };
            self.pos = at;
            return;
        }

        // §5 `Warp`: the body is the span between the two edges, and the leading edge is
        // what the caret's origin follows.
        if self.variant == CursorMotion::Warp {
            let local = self.elapsed / self.scale;
            for axis in 0..2 {
                let from = self.origin[axis];
                let distance = f64::from(self.target[axis]) - from;
                self.pos[axis] =
                    from + distance * ease_out_quart((local / Self::WARP_LEAD).clamp(0.0, 1.0));
            }
            return;
        }

        // A longer Duration is a slower chase, not a different curve.
        let rate = self.chase_rate / self.scale.max(0.05);
        let k = (dt * rate).min(1.0);
        for axis in 0..2 {
            let target = f64::from(self.target[axis]);
            self.pos[axis] += (target - self.pos[axis]) * k;
            if (target - self.pos[axis]).abs() < 0.002 {
                self.pos[axis] = target;
            }
        }

        // §5's `Arc`: above the threshold the caret bows off the straight line, so a jump
        // to the start of the line is distinguishable from a jump to the next word. Below
        // it, `Arc` *is* `Ease` — which is why this is a displacement on top of the chase
        // rather than a separate path.
        if self.variant == CursorMotion::Arc && self.jump_cols() > ARC_MIN_COLS {
            let span = f64::from(self.target[0]) - self.origin[0];
            if span.abs() > f64::EPSILON {
                let travelled = ((self.pos[0] - self.origin[0]) / span).clamp(0.0, 1.0);
                // A half-sine: zero at both ends, so the caret still lands exactly on the
                // lattice (§0.3) however far it bowed in the middle.
                self.arc_offset_y = -(travelled * std::f64::consts::PI).sin() * 0.35;
            }
        }
    }

    /// §5's `Spring`: `k = 520`, `c = 30`, integrated semi-implicitly so a long frame
    /// cannot make it blow up the way explicit Euler would.
    fn advance_spring(&mut self, dt: f64) {
        // Sub-stepped at 4 ms: at 520 the spring is stiff enough that one 16 ms step is
        // past the stability limit, and a dropped frame would otherwise fling the caret.
        let steps = ((dt / 0.004).ceil() as u32).clamp(1, 16);
        let h = dt / f64::from(steps);
        for _ in 0..steps {
            for axis in 0..2 {
                let target = f64::from(self.target[axis]);
                let accel = (target - self.pos[axis]) * SPRING_K - self.spring_vel[axis] * SPRING_C;
                self.spring_vel[axis] += accel * h;
                self.pos[axis] += self.spring_vel[axis] * h;
            }
        }
        for axis in 0..2 {
            let target = f64::from(self.target[axis]);
            if (target - self.pos[axis]).abs() < 0.002 && self.spring_vel[axis].abs() < 0.02 {
                self.pos[axis] = target;
                self.spring_vel[axis] = 0.0;
            }
        }
    }

    /// `Smear`'s trail along the path travelled and `Phosphor`'s time-decayed one.
    ///
    /// Both read the same time-stamped history, so both are the same length in *seconds*
    /// at any refresh rate — §4.6 requires that of `Phosphor` explicitly, and `Smear` has
    /// exactly the same failure mode.
    fn advance_trail(&mut self, now: f64) {
        if self.scale <= 0.0
            || !matches!(self.variant, CursorMotion::Smear | CursorMotion::Phosphor)
        {
            self.trail.clear();
            self.history.clear();
            return;
        }
        let position = self.position();
        // One entry per frame in, everything older than the longest lag any variant asks
        // for out. The window is fixed, so the buffer settles at ~26 entries at 60 Hz and
        // ~52 at 120 and never grows again — no allocation on the caret path.
        self.history.push((position, now));
        let cutoff = now - HISTORY_SPAN * self.scale;
        let live = self.history.partition_point(|(_, at)| *at < cutoff);
        if live > 0 {
            self.history.drain(..live);
        }

        self.trail.clear();
        match self.variant {
            CursorMotion::Smear => {
                // §4.4: six ghosts, each lagging the caret by `1.4 · (i+1)` of the
                // prototype's frames, with alpha gated on speed so a parked caret has no
                // trail at all.
                let speed = self.velocity[0].hypot(self.velocity[1]);
                let gate = (speed / SMEAR_FULL_SPEED_CELLS).clamp(0.0, 1.0) as f32;
                if gate <= 0.01 {
                    return;
                }
                for i in 0..SMEAR_GHOSTS {
                    let lag = SMEAR_LAG_STEP * (i + 1) as f64 * self.scale;
                    let alpha = gate * (1.0 - i as f32 / SMEAR_GHOSTS as f32) * SMEAR_ALPHA;
                    if alpha <= 0.01 {
                        continue;
                    }
                    self.trail.push((self.sample(now - lag), alpha));
                }
                // Oldest first, so the caller draws the faintest ghost furthest back.
                self.trail.reverse();
            }
            CursorMotion::Phosphor => {
                // §4.6: the vacated position is retained and multiplied by 0.86 **per
                // 16.7 ms**. Sampling the history on that same fixed step is what keeps
                // the trail the same length in points at 60 and at 120 Hz — a per-frame
                // ring capped at eight entries covered half the wall time on ProMotion.
                for i in 1..=TRAIL_MAX {
                    let lag = PHOSPHOR_STEP * i as f64 * self.scale;
                    let alpha = PHOSPHOR_DECAY.powi(i as i32) * 0.7;
                    if alpha <= 0.02 {
                        break;
                    }
                    let at = self.sample(now - lag);
                    // A caret that has been parked longer than the lag samples its own
                    // position; drawing eight ghosts on top of the caret is a brightness
                    // step, not a trail.
                    if (at[0] - position[0]).abs() + (at[1] - position[1]).abs() < 0.01 {
                        break;
                    }
                    self.trail.push((at, alpha));
                }
                self.trail.reverse();
            }
            _ => {}
        }
    }

    /// Where the caret was at `at`, interpolated between the two history entries either
    /// side of it. Clamps to the oldest entry, which is what makes a trail shorter than
    /// its nominal length while the caret is still filling its history.
    fn sample(&self, at: f64) -> [f64; 2] {
        let Some((oldest, oldest_at)) = self.history.first().copied() else {
            return self.position();
        };
        if at <= oldest_at {
            return oldest;
        }
        let index = self.history.partition_point(|(_, stamp)| *stamp < at);
        let Some(&(next, next_at)) = self.history.get(index) else {
            return self.position();
        };
        let (previous, previous_at) = self.history[index - 1];
        let span = next_at - previous_at;
        if span <= f64::EPSILON {
            return next;
        }
        let t = (at - previous_at) / span;
        [
            previous[0] + (next[0] - previous[0]) * t,
            previous[1] + (next[1] - previous[1]) * t,
        ]
    }

    pub fn position(&self) -> [f64; 2] {
        [self.pos[0], self.pos[1] + self.arc_offset_y]
    }

    /// Whether another frame can still change the caret's finite motion effects.
    /// Blink is scheduled separately by [`Self::next_blink_transition`].
    #[must_use]
    pub fn is_animating(&self) -> bool {
        if self.scale <= 0.0 || self.variant == CursorMotion::Snap {
            return false;
        }
        let target = [f64::from(self.target[0]), f64::from(self.target[1])];
        let travelling = (self.pos[0] - target[0]).abs() > 0.002
            || (self.pos[1] - target[1]).abs() > 0.002
            || self.arc_offset_y.abs() > 0.002
            || self.spring_vel[0].abs() > 0.02
            || self.spring_vel[1].abs() > 0.02;
        let keyed = match self.variant {
            CursorMotion::Warp => {
                self.elapsed < (Self::WARP_TRAIL_DELAY + Self::WARP_TRAIL) * self.scale
            }
            CursorMotion::Beam => self.elapsed < Self::BEAM_WINDOW * self.scale,
            _ => false,
        };
        travelling || keyed || !self.trail.is_empty() || self.squash(false).0 > 1.001
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The next instant the blink flips, or `None` when it never will.
    ///
    /// This is what lets an idle terminal submit no frames at all, as the design requires: the
    /// pacer sleeps until the transition instead of polling. Returning a small fixed
    /// delay here — as an earlier draft did — schedules a wake every 50 ms and pins an
    /// idle terminal at ~20 fps, which defeats the whole three-state design.
    pub fn next_blink_transition(&self, now: f64, blink_enabled: bool) -> Option<f64> {
        if !blink_enabled || !self.blinks {
            return None;
        }
        // §5.4's idle stop: past it the caret is solid forever, so there is nothing left
        // to wake for. Returning `None` here is what lets the pacer reach zero frames.
        let stop_at = self.blink_origin + BLINK_IDLE_STOP;
        if now >= stop_at {
            return None;
        }
        if now - self.last_keystroke < BLINK_SUPPRESS {
            // Solid while typing; the next possible flip is when suppression lifts.
            return Some(self.last_keystroke + BLINK_SUPPRESS);
        }

        // `visible = sin(t / 0.290) > -0.35`, so the state flips where the sine crosses
        // -0.35 — twice per period, at these two phases.
        let (a, b) = blink_edges();

        // Measured from the same origin the waveform is, so a keystroke or a retarget
        // moves the schedule with the phase it just reset.
        let elapsed = now - self.blink_origin;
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
        let next = self.blink_origin + (whole + next_phase) * BLINK_PERIOD;
        // The stop is itself a transition — the caret has to be drawn solid once when the
        // blink gives up, or it can freeze in an off phase.
        Some(next.min(stop_at))
    }
}

#[cfg(test)]
#[path = "motion/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "motion/shape_tests.rs"]
mod shape_tests;
