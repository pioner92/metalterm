#![cfg(test)]
//! Lift smoothness on the drawn text: position per frame (`feed_origin`), velocity
//! `step / dt`, and how fast that velocity changes, at 60 Hz, 120 Hz, a ProMotion wake-up
//! ramp and jittered intervals. Deterministic (virtual clock), ~5 s: each probe waits out
//! the real shell's startup first (a silent `$SHELL` hits the 1.6 s ceiling per probe, ~40 s).
//!
//! Measured 2026-09-16, empty and full buffer × 1/4/8/20 lines, every pattern: each command
//! is two lifts (prompt +1 row, output −(N+2) rows), whole-row travel, equal durations
//! within one frame, normalised jerk 3.50–3.98, no backward step; the drawn row (only on the
//! full buffer, where a tracked row exists) within 0.0004 px of the text. Four runs identical.
//! Since 2026-10-05 the empty buffer starts under the real prompt, so its prompt lift is gone
//! (48 lifts, not 64).
//! Injections, all red: fixed 1/60 dt (jerk ≤19.9, durations); alternating 1.6/0.4 dt (≤54.8);
//! every 5th advance frozen (≤73); lift covering 80% (≤58.7); rows moved 1.1× delta (drawn
//! gap 4.15 px); overshoot (9.43 px backward).

use super::feed::{FeedProbe, FrameSample};
use super::*;

const LINES: [usize; 4] = [1, 4, 8, 20];

struct Pattern {
    name: &'static str,
    ramp: &'static [f64],
    cycle: &'static [f64],
}

const PATTERNS: [Pattern; 4] = [
    Pattern { name: "60Hz", ramp: &[], cycle: &[1.0 / 60.0] },
    Pattern { name: "120Hz", ramp: &[], cycle: &[1.0 / 120.0] },
    Pattern {
        name: "wake",
        ramp: &[1.0 / 24.0, 1.0 / 30.0, 1.0 / 40.0, 1.0 / 60.0, 1.0 / 80.0],
        cycle: &[1.0 / 120.0],
    },
    Pattern {
        name: "jitter",
        ramp: &[],
        cycle: &[1.0 / 120.0, 1.0 / 40.0, 1.0 / 60.0, 1.0 / 120.0, 1.0 / 90.0],
    },
];

/// One lift as the eye sees it.
#[derive(Debug)]
struct Lift {
    frames: usize,
    seconds: f64,
    /// Signed travel in cells (negative is up).
    cells: f64,
    /// Largest `|Δv| / peak × duration / dt`: velocity change per frame, normalised.
    jerk: f64,
    /// Largest step against the direction of travel, px.
    backward: f64,
    /// The landing step was faster than the one before it.
    late_surge: bool,
    /// Largest disagreement between the drawn row's step and the text's step, px.
    drawn_gap: f64,
}

fn lifts(samples: &[FrameSample], cell: f64) -> Vec<Lift> {
    let mut groups: Vec<Vec<(f64, f64, Option<f64>)>> = Vec::new();
    let mut open = false;
    for pair in samples.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a.lifting || b.lifting {
            if !open {
                groups.push(Vec::new());
                open = true;
            }
            let drawn = a.drawn_y.zip(b.drawn_y).map(|(a, b)| b - a);
            groups.last_mut().unwrap().push((b.dt, b.origin - a.origin, drawn));
        } else {
            open = false;
        }
    }
    groups
        .into_iter()
        .filter(|g| g.iter().map(|s| s.1).sum::<f64>().abs() > 0.5)
        .map(|g| {
            let total: f64 = g.iter().map(|s| s.1).sum();
            let dir = total.signum();
            let seconds: f64 = g.iter().map(|s| s.0).sum();
            let v: Vec<f64> = g.iter().map(|s| dir * s.1 / s.0).collect();
            let peak = v.iter().copied().fold(0.0, f64::max);
            let last = v.len() - 1;
            let jerk = (1..last)
                .map(|i| {
                    let dt = (g[i].0 + g[i - 1].0) / 2.0;
                    (v[i] - v[i - 1]).abs() / peak * seconds / dt
                })
                .fold(0.0, f64::max);
            Lift {
                frames: g.len(),
                seconds,
                cells: total / cell,
                jerk,
                backward: g.iter().map(|s| -dir * s.1).fold(0.0, f64::max),
                late_surge: last > 0 && v[last] > v[last - 1] * 1.05 + 1.0,
                drawn_gap: g
                    .iter()
                    .filter_map(|s| s.2.map(|d| (d - s.1).abs()))
                    .fold(0.0, f64::max),
            }
        })
        .collect()
}

fn probe() -> Option<FeedProbe> {
    let mut probe = FeedProbe::new(1400.0, 1600.0)?;
    // Pinned: `settings.toml` decides the rows and the curve otherwise.
    probe.renderer.set_font_size(15.0);
    probe.renderer.motion.feed_lift = variants::FeedLift::Smooth;
    probe.frames(60);
    // Last: the real zsh's prompt (and its SIGWINCH redraw after the regrid) lands in wall
    // time, ~40-60 ms after spawn — mid-measurement unless waited out (failed 2026-10-05).
    probe.settle_shell();
    Some(probe)
}

fn run(probe: &mut FeedProbe, pattern: &Pattern, lines: usize) -> Vec<Lift> {
    probe.frames(30);
    probe.dt_ramp = pattern.ramp.to_vec();
    probe.dt_cycle = pattern.cycle.to_vec();
    // The jitter phase would otherwise depend on how many frames `settle_shell` took.
    probe.cycle_at = 0;
    probe.samples = Some(Vec::new());
    // One quiet frame first: a lift arms on the command's first frame, and its first step
    // is measured from here.
    probe.frames(1);
    probe.command("cmd", lines);
    let samples = probe.samples.take().unwrap_or_default();
    probe.dt_ramp.clear();
    probe.dt_cycle = vec![1.0 / 60.0];
    lifts(&samples, probe.renderer.layout.cell_h)
}

/// Normalised jerk ceiling: clean lifts measure 3.50–3.98; the injections below 6.3–73.
const MAX_JERK: f64 = 6.0;
/// Pixel tolerance for steps against travel and for drawn-row disagreement.
const MAX_PX: f64 = 0.5;

fn check(label: &str, lift: &Lift, reference: Option<&Lift>, max_dt: f64, bad: &mut Vec<String>) {
    let mut fail = |why: String| bad.push(format!("{label}: {why} — {lift:?}"));
    if lift.frames < 2 {
        fail("a lift of fewer than two frames is a jump".into());
    }
    if lift.jerk > MAX_JERK {
        fail(format!("velocity changed abruptly (jerk {:.1} > {MAX_JERK})", lift.jerk));
    }
    if lift.backward > MAX_PX {
        fail(format!("moved {:.2} px against its travel", lift.backward));
    }
    if lift.late_surge {
        fail("sped up on its landing frame".into());
    }
    if lift.drawn_gap > MAX_PX {
        fail(format!("drawn row diverged from the text by {:.2} px", lift.drawn_gap));
    }
    if (lift.cells - lift.cells.round()).abs() > 0.01 {
        fail("did not travel a whole number of rows".into());
    }
    if let Some(r) = reference {
        if (lift.cells - r.cells).abs() > 0.01 {
            fail(format!("travelled {:.3} rows where 60 Hz travels {:.3}", lift.cells, r.cells));
        }
        if (lift.seconds - r.seconds).abs() > max_dt + 1.0 / 60.0 {
            fail(format!("took {:.3} s where 60 Hz takes {:.3} s", lift.seconds, r.seconds));
        }
    }
}

#[test]
fn a_lift_moves_the_text_smoothly_at_any_frame_rate() {
    if FeedProbe::new(100.0, 100.0).is_none() {
        assert!(
            std::env::var_os("MT_REQUIRE_METAL_LIFT_COST").is_none(),
            "MT_REQUIRE_METAL_LIFT_COST is set but no Metal device or shell was available"
        );
        eprintln!("no Metal device or no shell; skipping");
        return;
    }
    let mut bad = Vec::new();
    let mut reference: Vec<Vec<Lift>> = Vec::new();
    for (p, pattern) in PATTERNS.iter().enumerate() {
        let max_dt = pattern.ramp.iter().chain(pattern.cycle).copied().fold(0.0, f64::max);
        let mut results = Vec::new();
        for lines in LINES {
            let Some(mut probe) = probe() else { return };
            results.push(("empty", lines, run(&mut probe, pattern, lines)));
        }
        let Some(mut probe) = probe() else { return };
        let rows = probe.rows();
        probe.burst(rows * 3);
        for lines in LINES {
            results.push(("full", lines, run(&mut probe, pattern, lines)));
        }
        for (i, (buffer, lines, lifts)) in results.iter().enumerate() {
            let label = format!("{} {buffer} {lines} line(s)", pattern.name);
            if lifts.is_empty() {
                bad.push(format!("{label}: no lift was observed"));
            }
            let refs = if p == 0 { None } else { reference.get(i) };
            if let Some(refs) = refs.filter(|r| r.len() != lifts.len()) {
                bad.push(format!("{label}: {} lifts where 60 Hz has {}", lifts.len(), refs.len()));
            }
            for (k, lift) in lifts.iter().enumerate() {
                println!("{label} #{k}: {lift:?}");
                check(&label, lift, refs.and_then(|r| r.get(k)), max_dt, &mut bad);
            }
        }
        if p == 0 {
            reference = results.into_iter().map(|r| r.2).collect();
        }
    }
    assert!(bad.is_empty(), "the lift is not smooth:\n  {}", bad.join("\n  "));
}
