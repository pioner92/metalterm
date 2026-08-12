//! `agent` — the ambient status light (`MOTION_SETTINGS.md` §6).
//!
//! Chrome around the session, not content. Three rules hold for every variant:
//! the light never covers a cell, never changes the grid's size, and **`NEEDS APPROVAL`
//! must be legible in peripheral vision** — it is the only state the user is *required*
//! to notice.
//!
//! The variant chooses the geometry; the state chooses colour, opacity and period. That
//! split is why one shader curve ([`shape_anim::AGENT`]) serves all six: each segment
//! differs from its neighbour only by phase.

use mt_core::Theme;

use crate::elements::kit::Role;
use crate::shape::{ShapeInstance, shape_anim};
use crate::variants::AgentLight;

/// §6's four states, with the periods and glow scalars from its table.
///
/// `Thinking` and `Approval` have **no source in this build**. The terminal knows when a
/// command is running and when it is not; "the agent is thinking" and "the agent wants
/// approval" need a signal no shell emits and no OSC in this build carries. They are
/// modelled here so the geometry is complete and testable, and so the first real signal
/// has somewhere to land — the same call `overlay/palette.rs` makes about its absent
/// `AGENT` group rather than inventing a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Thinking,
    Approval,
    Running,
    Idle,
}

impl AgentState {
    pub const ALL: [Self; 4] = [Self::Thinking, Self::Approval, Self::Running, Self::Idle];

    /// §6's label column. "These four words are the canonical state vocabulary."
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Thinking => "THINKING",
            Self::Approval => "NEEDS APPROVAL",
            Self::Running => "RUNNING TOOL",
            Self::Idle => "IDLE",
        }
    }

    /// §6 names the colours by role, not by hex, so a theme change carries them.
    #[must_use]
    pub const fn role(self) -> Role {
        match self {
            Self::Thinking => Role::Accent,
            Self::Approval => Role::Link,
            Self::Running | Self::Idle => Role::Ok,
        }
    }

    /// §6's glow column.
    #[must_use]
    pub const fn glow(self) -> f64 {
        match self {
            Self::Thinking => 0.5,
            Self::Approval => 1.0,
            Self::Running => 0.58,
            Self::Idle => 0.12,
        }
    }

    /// §6's period column, milliseconds.
    #[must_use]
    pub const fn period_ms(self) -> f64 {
        match self {
            Self::Thinking => 3400.0,
            Self::Approval => 1500.0,
            Self::Running => 2200.0,
            Self::Idle => 5500.0,
        }
    }
}

/// Ring thickness, points. §6 calls `Hairline` a 1 px ring and `Meter` a 2 px fill.
const HAIRLINE_PT: f64 = 1.0;
const RAIL_PT: f64 = 2.0;
const METER_PT: f64 = 2.0;

/// §6: 22 marks along the top edge for `Ticks`.
const TICK_COUNT: usize = 22;
const TICK_LEN_PT: f64 = 10.0;

/// `Chase`'s dash pitch in points. §6 and §10: the dash period must be **normalised
/// against perimeter length**, or a very wide window changes the rhythm. Deriving the
/// dash *count* from the perimeter at a fixed pitch is that normalisation.
const DASH_PITCH_PT: f64 = 26.0;
const DASH_DUTY: f64 = 0.55;

/// Segments `Hairline` splits its ring into, so the highlight slides rather than blinks.
const HAIRLINE_SEGMENTS: usize = 28;

/// Inset from the window edge, points — the window's own corner radius band.
const INSET_PT: f64 = 1.0;

/// Emits the light for one state into an overlay list.
///
/// `viewport` is the **whole window** in device pixels, not the grid rect: `shape.metal`
/// projects against the full viewport, so the light can sit in the chrome band without a
/// second pass.
pub fn draw(
    out: &mut Vec<ShapeInstance>,
    variant: AgentLight,
    state: AgentState,
    viewport: [f64; 2],
    scale: f64,
    theme: &Theme,
) {
    if variant == AgentLight::Off {
        // §6: state is carried by the status-bar label alone.
        return;
    }
    let (w, h) = (viewport[0], viewport[1]);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let colour = state.role().at(theme, state.glow() as f32);
    let period = state.period_ms();
    let inset = INSET_PT * scale;
    let mut push = |x: f64, y: f64, sw: f64, sh: f64, phase: f64| {
        out.push(ShapeInstance {
            origin: [x as f32, y as f32],
            size: [sw.max(1.0) as f32, sh.max(1.0) as f32],
            radius: 0.0,
            stroke_w: 0.0,
            fill: colour,
            stroke_col: 0,
            grad_to: 0,
            birth_ms: 0,
            anim: shape_anim::agent(period, phase),
            square_corners: 0,
        });
    };

    match variant {
        AgentLight::Off => {}
        AgentLight::Hairline => {
            // A 1 px ring with a highlight sliding around it. Quietest of the six —
            // and §6 warns it is *wrong for approval*, because a 1 px ring is exactly
            // what peripheral vision drops. The warning is the user's to heed; the row
            // offers it because §6 lists it.
            let t = HAIRLINE_PT * scale;
            let perimeter = 2.0 * (w + h);
            for i in 0..HAIRLINE_SEGMENTS {
                let phase = i as f64 / HAIRLINE_SEGMENTS as f64;
                let along = phase * perimeter;
                let step = perimeter / HAIRLINE_SEGMENTS as f64;
                let (x, y, sw, sh) = walk_perimeter(along, step, w, h, t, inset);
                push(x, y, sw, sh, phase);
            }
        }
        AgentLight::Chase => {
            // Dashed perimeter, clockwise. The dash *count* comes from the perimeter, so
            // the rhythm is the same on a narrow window and a wide one (§10).
            let t = HAIRLINE_PT * scale;
            let perimeter = 2.0 * (w + h);
            let dashes = (perimeter / (DASH_PITCH_PT * scale)).round().max(4.0) as usize;
            let step = perimeter / dashes as f64;
            for i in 0..dashes {
                let phase = i as f64 / dashes as f64;
                let (x, y, sw, sh) =
                    walk_perimeter(phase * perimeter, step * DASH_DUTY, w, h, t, inset);
                push(x, y, sw, sh, phase);
            }
        }
        AgentLight::Meter => {
            // 2 px fill along the bottom edge only. The one variant that could express
            // *progress* rather than activity — it takes a step count this build has no
            // source for, so it reads as activity until one arrives.
            let t = METER_PT * scale;
            push(inset, h - t - inset, w - inset * 2.0, t, 0.0);
        }
        AgentLight::Rails => {
            // §6's default: left and right edges, animating centre-out. Vertical edges
            // sit where horizontal motion does not, so `NEEDS APPROVAL` is caught without
            // looking — and rails never collide with the tab strip or the status bar.
            let t = RAIL_PT * scale;
            let half = (h / 2.0).max(1.0);
            const RUNGS: usize = 12;
            for i in 0..RUNGS {
                let f = i as f64 / RUNGS as f64;
                let len = half / RUNGS as f64;
                // Centre-out: both halves share a phase, so the two rails are mirrored
                // rather than merely parallel.
                for side_x in [inset, w - t - inset] {
                    push(side_x, h / 2.0 + f * half, t, len, f);
                    push(side_x, h / 2.0 - (f + 1.0) * len, t, len, f);
                }
            }
        }
        AgentLight::Ticks => {
            // 22 marks along the top edge, in sequence. §6: the most literal reading of
            // "working", and it competes with the tab strip when that is visible.
            let t = HAIRLINE_PT * scale;
            let len = TICK_LEN_PT * scale;
            let pitch = w / TICK_COUNT as f64;
            for i in 0..TICK_COUNT {
                let phase = i as f64 / TICK_COUNT as f64;
                push(inset + i as f64 * pitch, inset, t.max(pitch * 0.18), len, phase);
            }
        }
    }
}

/// Maps a distance along the window perimeter to a segment rect, clockwise from the
/// top-left. Returns `(x, y, w, h)` in device pixels.
///
/// One helper for `Hairline` and `Chase` because they differ only in how much of each
/// step they fill — which is the actual difference between a sliding highlight and a
/// dashed run.
fn walk_perimeter(
    along: f64,
    length: f64,
    w: f64,
    h: f64,
    thickness: f64,
    inset: f64,
) -> (f64, f64, f64, f64) {
    let (iw, ih) = ((w - inset * 2.0).max(1.0), (h - inset * 2.0).max(1.0));
    let along = along.rem_euclid(2.0 * (iw + ih));
    if along < iw {
        // Top edge, left to right.
        (inset + along, inset, length.min(iw - along), thickness)
    } else if along < iw + ih {
        // Right edge, downward.
        let d = along - iw;
        (inset + iw - thickness, inset + d, thickness, length.min(ih - d))
    } else if along < iw * 2.0 + ih {
        // Bottom edge, right to left.
        let d = along - iw - ih;
        let seg = length.min(iw - d);
        (inset + iw - d - seg, inset + ih - thickness, seg, thickness)
    } else {
        // Left edge, upward.
        let d = along - iw * 2.0 - ih;
        let seg = length.min(ih - d);
        (inset, inset + ih - d - seg, thickness, seg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::default_theme;

    const VIEWPORT: [f64; 2] = [1600.0, 1000.0];

    fn emit(variant: AgentLight, state: AgentState) -> Vec<ShapeInstance> {
        let mut out = Vec::new();
        draw(&mut out, variant, state, VIEWPORT, 2.0, &default_theme());
        out
    }

    /// §6: the light never covers a cell and never leaves the window. Every segment of
    /// every variant has to stay inside the frame it is drawn on.
    #[test]
    fn no_variant_escapes_the_window() {
        for variant in [
            AgentLight::Hairline,
            AgentLight::Chase,
            AgentLight::Meter,
            AgentLight::Rails,
            AgentLight::Ticks,
        ] {
            for shape in emit(variant, AgentState::Running) {
                let (x, y) = (f64::from(shape.origin[0]), f64::from(shape.origin[1]));
                let (w, h) = (f64::from(shape.size[0]), f64::from(shape.size[1]));
                assert!(
                    x >= -0.5 && y >= -0.5,
                    "{variant:?} segment starts off-window at {x},{y}"
                );
                assert!(
                    x + w <= VIEWPORT[0] + 0.5 && y + h <= VIEWPORT[1] + 0.5,
                    "{variant:?} segment ends off-window at {},{}",
                    x + w,
                    y + h
                );
            }
        }
    }

    /// §6: `Off` is a real state — the label carries it, and nothing is drawn.
    #[test]
    fn off_emits_nothing() {
        for state in AgentState::ALL {
            assert!(emit(AgentLight::Off, state).is_empty(), "{state:?} drew with Off");
        }
    }

    /// §6 and §10: `Chase` normalises its dash period against perimeter length, so the
    /// rhythm does not change with the window's width.
    #[test]
    fn chase_normalises_its_dash_period() {
        let pitch_for = |w: f64| {
            let mut out = Vec::new();
            draw(
                &mut out,
                AgentLight::Chase,
                AgentState::Running,
                [w, 1000.0],
                2.0,
                &default_theme(),
            );
            let perimeter = 2.0 * (w + 1000.0);
            perimeter / out.len() as f64
        };
        let narrow = pitch_for(800.0);
        let wide = pitch_for(3200.0);
        assert!(
            (narrow - wide).abs() / narrow < 0.05,
            "the dash pitch moved from {narrow} to {wide} with window width"
        );
    }

    /// §6's table, verbatim. `NEEDS APPROVAL` is the state the user is *required* to
    /// notice, so it must be both the brightest and the fastest of the four.
    #[test]
    fn approval_is_the_loudest_state() {
        for other in [AgentState::Thinking, AgentState::Running, AgentState::Idle] {
            assert!(
                AgentState::Approval.glow() > other.glow(),
                "{other:?} is at least as bright as approval"
            );
            assert!(
                AgentState::Approval.period_ms() < other.period_ms(),
                "{other:?} is at least as fast as approval"
            );
        }
        assert_eq!(AgentState::Approval.role(), Role::Link);
        assert_eq!(AgentState::Idle.glow(), 0.12);
        assert_eq!(AgentState::Idle.period_ms(), 5500.0);
    }

    /// The phase has to actually vary across a variant's segments, or the "sliding
    /// highlight" and the 22-tick sweep are a synchronised blink.
    #[test]
    fn sequenced_variants_give_their_segments_distinct_phases() {
        for variant in [AgentLight::Hairline, AgentLight::Chase, AgentLight::Ticks] {
            let phases: std::collections::HashSet<u32> = emit(variant, AgentState::Running)
                .iter()
                .map(|s| s.anim >> 20)
                .collect();
            assert!(
                phases.len() > 3,
                "{variant:?} gave its segments {} distinct phases",
                phases.len()
            );
        }
    }
}
