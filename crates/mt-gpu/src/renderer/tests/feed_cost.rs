#![cfg(test)]
//! Lift cost as load-free counts: `scroll_rebuilds` (full grid rebuilds) per lift.
//! A lift should pay one rebuild per line crossed, not one per frame. No FPS here: the
//! probe runs a fixed virtual 1/60 clock; the timings live in `probe_lift_frame_time`.
//!
//! Baseline 2026-09-16, M3 Max, debug = release, 1400x1600@2x, 15 pt (28 rows, 58 lines
//! of history), bit-identical across runs. Rebuilds / lift frames:
//!
//! | lines | empty  | full   |
//! | ----- | ------ | ------ |
//! | 1     | 0 / 40 | 6 / 40 |
//! | 4     | 0 / 50 | 9 / 50 |
//! | 8     | 0 / 50 | 12 / 50 |
//! | 20    | 0 / 50 | 16 / 50 |
//! | 30    | 0 / 15 | 2 / 15 |
//!
//! 2026-10-05: `probe()` now waits for the real prompt (it used to land mid-run), so the
//! empty column loses the harness prompt's +1 lift (15 frames): 0/25, 0/35 ×3, 0/0. The first
//! injection is then red in 9 cells: empty-30 only streams, so it has no lift to break.
//!
//! Injections in `apply_scroll`'s `lines_changed`, both red in all ten cells:
//! `|| self.scroll.feed_is_animating()` (80/40 … 103/50) and `= true` (~1,250).

use super::feed::{FeedProbe, FrameCost};
use super::*;

/// 30 lines plus the prompt exceeds `FEED_SMOOTH_LINES`: the degraded catch-up boundary.
const OUTPUT_LINES: [usize; 5] = [1, 4, 8, 20, 30];

struct Reading {
    lines: usize,
    rebuilds: u32,
    lift_frames: u32,
}

impl Reading {
    fn report(&self, scenario: &str) -> String {
        format!(
            "{scenario} | {:2} line(s) out | {:3} rebuilds | {:3} lift frames",
            self.lines, self.rebuilds, self.lift_frames
        )
    }
}

/// Settles first so rows still landing from setup are not charged to the command.
fn measure(probe: &mut FeedProbe, lines: usize) -> Reading {
    probe.frames(30);
    probe.mark();
    probe.command("cmd", lines);
    Reading {
        lines,
        rebuilds: probe.rebuilds(),
        lift_frames: probe.lift_frames,
    }
}

/// Pinned: the row count, and so the baseline, would otherwise follow `settings.toml`.
const FONT_SIZE: f64 = 15.0;

/// Skips without Metal unless `MT_REQUIRE_METAL_LIFT_COST` is set, so CI cannot pass silently.
fn probe() -> Option<FeedProbe> {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        assert!(
            std::env::var_os("MT_REQUIRE_METAL_LIFT_COST").is_none(),
            "MT_REQUIRE_METAL_LIFT_COST is set but no Metal device or shell was available"
        );
        eprintln!("no Metal device or no shell; skipping");
        return None;
    };
    probe.renderer.set_font_size(FONT_SIZE);
    probe.renderer.motion.feed_lift = variants::FeedLift::Smooth;
    probe.frames(60);
    // Last, as in `feed_smooth`: the real shell's prompt otherwise lands mid-measurement.
    probe.settle_shell();
    Some(probe)
}

/// Rebuilds a command pays beyond its lines (dock band, prompt, echo): measured 5.
const GEOMETRY_REBUILDS: u32 = 8;

#[test]
fn a_lift_rebuilds_the_grid_per_line_it_crosses_not_per_frame() {
    if !cfg!(debug_assertions) {
        eprintln!("scroll_rebuilds is debug-only; skipping");
        return;
    }
    let mut failures = Vec::new();
    let mut check = |scenario: &str, reading: &Reading, ok: bool, rule: &str| {
        println!("{}", reading.report(scenario));
        if !ok {
            failures.push(format!("{} — {rule}", reading.report(scenario)));
        }
    };

    // Empty buffer, fresh probe per size: no history to borrow, so zero rebuilds.
    for lines in OUTPUT_LINES {
        let Some(mut probe) = probe() else {
            return;
        };
        let reading = measure(&mut probe, lines);
        // Output moves N + 2 rows (prompt, command line); past the limit it streams unlifted,
        // and only the harness prompt's lift may run — absent once the real prompt is up.
        let streams = lines as f64 + 2.0 > crate::scroll::FEED_SMOOTH_LINES;
        let ok = (streams || reading.lift_frames > 0) && reading.rebuilds == 0;
        check(
            "empty",
            &reading,
            ok,
            "an empty-buffer lift must run (or stream, past the limit) and never rebuild the grid",
        );
    }

    // Full screen with history: every arriving row pushes one into history.
    let Some(mut probe) = probe() else {
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 3);
    assert!(
        probe.renderer.scrollback_lines() > 0.0,
        "no history was built"
    );
    println!(
        "geometry: {rows} rows, cell {:.1} px, {:.0} lines of history",
        probe.renderer.layout.cell_h,
        probe.renderer.scrollback_lines()
    );
    for lines in OUTPUT_LINES {
        let reading = measure(&mut probe, lines);
        let bounded = reading.rebuilds <= lines as u32 + GEOMETRY_REBUILDS;
        // Most lift frames must take the translate-only branch.
        let mostly_cheap = reading.rebuilds * 2 <= reading.lift_frames;
        check(
            "full",
            &reading,
            reading.lift_frames > 0 && bounded && mostly_cheap,
            "a full-buffer lift may rebuild once per line plus the command's own geometry, \
             and never on most of its frames",
        );
    }

    assert!(
        failures.is_empty(),
        "the lift got more expensive:\n  {}",
        failures.join("\n  ")
    );
}

#[derive(Clone, Copy)]
struct FrameTime {
    poll_ms: f64,
    prepare_ms: f64,
    encode_ms: f64,
    gpu_ms: Option<f64>,
}

impl FrameTime {
    fn cpu_ms(self) -> f64 {
        self.poll_ms + self.prepare_ms + self.encode_ms
    }
}

/// One 120 Hz frame.
const BUDGET_MS: f64 = 1000.0 / 120.0;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = ((p * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// Encodes every frame into a headless layer (as `tests/whole_frame.rs`) and times lift frames.
fn attach_drawable(probe: &mut FeedProbe) -> std::rc::Rc<std::cell::RefCell<Vec<FrameTime>>> {
    use objc2_foundation::NSSize;
    use objc2_quartz_core::CAMetalLayer;

    let samples = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = std::rc::Rc::clone(&samples);
    let layer = CAMetalLayer::new();
    layer.setDevice(Some(&probe.renderer.ctx.gpu.device));
    layer.setPixelFormat(crate::gpu::DRAWABLE_FORMAT);
    layer.setDrawableSize(NSSize::new(1400.0, 1600.0));
    probe.after_prepare = Some(Box::new(move |renderer: &mut Renderer, now: f64, cost: &FrameCost| {
        let Some(cpu_start) = cost.cpu_start else {
            return;
        };
        let Some(drawable) = layer.nextDrawable() else {
            return;
        };
        let slot = renderer.frame_index % FRAMES_IN_FLIGHT;
        let encoding = std::time::Instant::now();
        // Every frame, presented: skipping frames changed the lifts, `Deferred` skewed the
        // GPU timer. Headless drawables still pace at 8.33 ms, hence ~207 s a run.
        renderer.encode_frame(now, cpu_start, &drawable, crate::Present::OnCommandBuffer);
        let encode = encoding.elapsed();
        renderer.wait_for_slot(slot); // resolves this frame's own GPU timer
        if cost.lifting {
            sink.borrow_mut().push(FrameTime {
                poll_ms: cost.poll.as_secs_f64() * 1e3,
                prepare_ms: cost.prepare.as_secs_f64() * 1e3,
                encode_ms: encode.as_secs_f64() * 1e3,
                gpu_ms: renderer.timers[slot].last_ms(),
            });
        }
    }));
    samples
}

fn report_times(scenario: &str, lines: usize, samples: &[FrameTime]) {
    if samples.is_empty() {
        println!("{scenario} | {lines:2} | no lift frames");
        return;
    }
    let mut cpu: Vec<f64> = samples.iter().map(|s| s.cpu_ms()).collect();
    cpu.sort_by(f64::total_cmp);
    let mut prepare: Vec<f64> = samples.iter().map(|s| s.prepare_ms).collect();
    prepare.sort_by(f64::total_cmp);
    let mut gpu: Vec<f64> = samples.iter().filter_map(|s| s.gpu_ms).collect();
    gpu.sort_by(f64::total_cmp);
    let over = cpu.iter().filter(|&&ms| ms > BUDGET_MS).count();
    let gpu_text = if gpu.is_empty() {
        "      n/a".to_string()
    } else {
        format!("{:5.2}/{:5.2}", percentile(&gpu, 0.5), gpu[gpu.len() - 1])
    };
    println!(
        "{scenario} | {lines:2} | {:3} | {:5.2}/{:5.2}/{:5.2} | {:5.2} | {gpu_text} | {over}",
        samples.len(),
        percentile(&cpu, 0.5),
        percentile(&cpu, 0.95),
        cpu[cpu.len() - 1],
        percentile(&prepare, 0.5),
    );
}

/// Lift frame time, CPU and GPU. Prints only (METHOD §9); the counts above are the gate.
/// `cargo test --release -p mt-gpu --lib probe_lift_frame_time -- --ignored --nocapture`
///
/// 2026-09-16, M3 Max, release, five separate processes (2,050 lift frames). Load at
/// start 30.7 for run 1, ~5 for runs 2–5. ms; p50 is the range of run medians.
///
/// | case     | CPU p50   | CPU max 2–5 | CPU max r1 | GPU p50 | GPU max 2–5 | GPU max r1 | >8.33 |
/// | -------- | --------- | ----------- | ---------- | ------- | ----------- | ---------- | ----- |
/// | empty 1  | 0.02–0.19 | 3.26 | 4.07 | 0.12 | 3.70 | 7.23 | 0 |
/// | empty 4  | 0.02–0.17 | 0.93 | 0.83 | 0.12 | 2.18 | 1.64 | 0 |
/// | empty 8  | 0.02–0.19 | 0.44 | 0.35 | 0.12 | 2.88 | 1.65 | 0 |
/// | empty 20 | 0.02–0.14 | 0.50 | 1.03 | 0.12 | 3.87 | 0.61 | 0 |
/// | empty 30 | 0.02–0.15 | 0.34 | 0.31 | 0.12 | 1.09 | 0.12 | 0 |
/// | full 1   | 0.03–0.15 | 0.92 | 0.31 | 0.12 | 1.44 | 2.00 | 0 |
/// | full 4   | 0.02–0.15 | 0.57 | 0.44 | 0.12 | 3.14 | 0.89 | 0 |
/// | full 8   | 0.02–0.17 | 0.69 | 0.82 | 0.12 | 1.13 | 1.51 | 0 |
/// | full 20  | 0.02–0.18 | 1.42 | 0.40 | 0.12 | 3.46 | 0.44 | 0 |
/// | full 30  | 0.05–0.19 | 0.80 | 0.33 | 0.06–0.12 | 2.57 | 1.18 | 0 |
#[test]
#[ignore = "diagnostic; prints timings"]
fn probe_lift_frame_time() {
    println!("scenario | lines | frames | cpu p50/p95/max | prepare p50 | gpu p50/max | over budget");
    for lines in OUTPUT_LINES {
        let Some(mut probe) = probe() else {
            return;
        };
        let samples = attach_drawable(&mut probe);
        // Warm with one line so the timed command still lands on an empty screen.
        measure(&mut probe, 1);
        samples.borrow_mut().clear();
        measure(&mut probe, lines);
        report_times("empty", lines, &samples.borrow());
    }
    let Some(mut probe) = probe() else {
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 3);
    let samples = attach_drawable(&mut probe);
    for lines in OUTPUT_LINES {
        measure(&mut probe, lines);
        samples.borrow_mut().clear();
        measure(&mut probe, lines);
        report_times("full ", lines, &samples.borrow());
    }
}

/// What the per-frame additions cost, in nanoseconds, against a 16.7 ms frame.
///
/// Two things now run on every frame that did not before: `apply_scroll`, which
/// pushes the anchor's fill and the scroll position into the model, and
/// `note_feed_displacement`, which measures how far the content moved. Min-of-N
/// rather than the mean — the mean measures the machine's other work.
#[test]
#[ignore = "diagnostic; prints timings"]
fn probe_per_frame_cost() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 2);

    // A batch per sample: one call is under the timer's resolution. Min of the batch
    // means, so the machine's other work cannot make this look worse than it is.
    const BATCH: u32 = 2_000;
    let time = |label: &str, mut f: Box<dyn FnMut(&mut Renderer)>, probe: &mut FeedProbe| {
        for _ in 0..BATCH {
            f(&mut probe.renderer);
        }
        let mut best = f64::MAX;
        for _ in 0..20 {
            let start = std::time::Instant::now();
            for _ in 0..BATCH {
                f(&mut probe.renderer);
            }
            best = best.min(start.elapsed().as_secs_f64() / f64::from(BATCH) * 1e9);
        }
        println!("  {label:28} {best:8.1} ns");
    };

    println!("per-frame additions, quiet terminal, {} rows:", rows);
    time(
        "content_origin",
        Box::new(|r| {
            std::hint::black_box(r.content_origin());
        }),
        &mut probe,
    );
    time(
        "apply_scroll",
        Box::new(|r| r.apply_scroll(1.0)),
        &mut probe,
    );
    time(
        "note_feed_displacement",
        Box::new(|r| r.note_feed_displacement(1.0)),
        &mut probe,
    );
    // Not per frame — per scroll event and once per pump — but it is the one thing a
    // wheel notch newly pays for, so it belongs on the same scale as the frame budget.
    time(
        "max_scroll",
        Box::new(|r| {
            std::hint::black_box(r.max_scroll());
        }),
        &mut probe,
    );
    // Does the anchor's fill flicker? Every change re-pushes the model's view offset,
    // which marks every row dirty and rebuilds the grid — cheap once, not per frame.
    let mut changes = 0u32;
    let mut previous = probe.renderer.applied_scroll_lines;
    let before = probe.renderer.scrollback_lines();
    probe.command("echo", 4);
    for _ in 0..120 {
        probe.frame();
        if probe.renderer.applied_scroll_lines != previous {
            changes += 1;
            previous = probe.renderer.applied_scroll_lines;
        }
    }
    println!(
        "  view offset changed {changes}x across one command ({} -> {} lines of history)",
        before,
        probe.renderer.scrollback_lines()
    );

    // What the dock's band used to cost twice per command. Measured on a scrollback
    // worth having, because that is what the cost scales with.
    for chunk in 0..12 {
        let mut bytes = Vec::new();
        for line in 0..200 {
            bytes.extend_from_slice(
                format!("history line {chunk}-{line} with some text on it\r\n").as_bytes(),
            );
        }
        if let Some(session) = probe.renderer.session.as_mut() {
            session.feed_bytes(&bytes);
        }
        probe.frames(4);
    }
    let size = probe.renderer.win_size();
    let mut best = f64::MAX;
    for _ in 0..20 {
        let start = std::time::Instant::now();
        if let Some(session) = probe.renderer.session.as_mut() {
            session.resize(size, false);
        }
        best = best.min(start.elapsed().as_secs_f64() * 1e6);
    }
    println!(
        "  one buffer rewrap            {best:8.1} us ({} lines of history)",
        probe.renderer.scrollback_lines()
    );

    let mut frames = 0u32;
    let start = std::time::Instant::now();
    let mut best = std::time::Duration::from_secs(1);
    while frames < 400 {
        let at = std::time::Instant::now();
        probe.frame();
        best = best.min(at.elapsed());
        frames += 1;
    }
    println!(
        "  {:28} {:6} ns (min of {frames}, {:.1} ms total)",
        "whole frame",
        best.as_nanos(),
        start.elapsed().as_secs_f64() * 1000.0
    );
}
