//! A lift in the selected tab beside an idle tab, then beside a TUI repainting at ~60 Hz
//! in another tab. Counts only: rebuilds (`scroll_rebuilds`) and display ticks during the
//! lift that submitted no frame. The TUI's frame counter proves contention was live.
//!
//! 2026-09-16, M3 Max, debug, 7 clean runs, 60 Hz offscreen link. Idle → contended:
//!
//! | lines | rebuilds      | lift ticks    | dropped |
//! | ----- | ------------- | ------------- | ------- |
//! | 1     | 4–6 → 4–5     | 16–18 → 17–18 | 0 → 0   |
//! | 8     | 11–12 → 10–12 | 31–33 → 31–32 | 0 → 0   |
//! | 20    | 13–17 → 13–16 | 29–33 → 30–33 | 0 → 0   |
//!
//! TUI drew 115–128 frames per sweep; max contended excess +2. Injections: rebuild on every
//! lift frame → 36–71 rebuilds, red (the idle/contended comparison alone missed 2 of 3
//! sizes); skip every third lift tick → "9 of 27 … 16 of 48 lift ticks drew nothing", red.

use super::*;

/// `feed_cost`'s sweep minus the 30-line boundary, which shell chunking makes unstable.
const SIZES: [usize; 3] = [1, 8, 20];

/// Extra rebuilds allowed under contention (shell chunking varies run to run).
const CONTENTION_REBUILDS: u32 = 3;

/// `feed_cost`'s absolute bound; the comparison alone misses a regression hitting both runs.
const GEOMETRY_REBUILDS: u32 = 8;

/// Lift ticks allowed to draw nothing (measured 0).
const DROPPED_FRAMES: u64 = 2;

struct LiftReading {
    lines: usize,
    rebuilds: u32,
    ticks: u64,
    submitted: u64,
}

impl LiftReading {
    fn dropped(&self) -> u64 {
        self.ticks.saturating_sub(self.submitted)
    }
}

/// Runs `seq 1 lines`; ticks count only while the lift is in flight at both ends.
fn measure_lift(pane: &TerminalView, lines: usize) -> Result<LiftReading, String> {
    if !wait_until(3.0, || !pane.lift_probe_for_test().1) {
        return Err("a previous lift never came to rest".into());
    }
    pump(0.2);
    let (rebuilds_before, ..) = pane.lift_probe_for_test();
    insert_text(pane, &format!("seq 1 {lines}\r"));

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut previous = pane.lift_probe_for_test();
    let (mut seen, mut ended) = (false, false);
    let (mut ticks, mut submitted) = (0, 0);
    while Instant::now() < deadline {
        pump(0.002);
        let current = pane.lift_probe_for_test();
        if previous.1 && current.1 {
            ticks += current.3 - previous.3;
            submitted += current.2 - previous.2;
        }
        seen |= current.1;
        previous = current;
        if seen && !current.1 {
            ended = true;
            break;
        }
    }
    if !seen {
        return Err(format!("`seq 1 {lines}` armed no lift"));
    }
    if !ended {
        return Err(format!("the lift for `seq 1 {lines}` was still running after 5 s"));
    }
    // Charge the following prompt's rebuilds to this command.
    pump(0.3);
    Ok(LiftReading {
        lines,
        rebuilds: pane.lift_probe_for_test().0 - rebuilds_before,
        ticks,
        submitted,
    })
}

fn measure_sweep(pane: &TerminalView) -> Result<Vec<LiftReading>, String> {
    SIZES.iter().map(|&lines| measure_lift(pane, lines)).collect()
}

fn tui_frames(path: &Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

pub(super) fn lift_contention_scenarios(
    mtm: MainThreadMarker,
    ctx: &Rc<GpuContext>,
    report: &mut Report,
) {
    report.run(
        "a lift beside a repainting TUI tab costs what it costs beside an idle one",
        || {
            let app = NSApplication::sharedApplication(mtm);
            let Some(new_tab) = menu_action(&app, "newTab:") else {
                return Err("the built menu has no newTab: item".to_owned());
            };
            let fixture = Fixture::new(mtm, ctx, "lift-contention");
            let counter = std::env::temp_dir().join(format!(
                "metal-terminal-lift-tui-{}.count",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&counter);
            let outcome = (|| {
                let _: bool = unsafe {
                    app.sendAction_to_from(
                        new_tab.action,
                        new_tab.target.as_deref(),
                        Some(&*fixture.pane),
                    )
                };
                pump(0.4);
                let other = fixture
                    .window
                    .firstResponder()
                    .and_then(|responder| responder.downcast::<TerminalView>().ok())
                    .filter(|pane| !std::ptr::eq(&**pane, &*fixture.pane))
                    .ok_or("New Tab did not make a second pane first responder")?;

                let select_measured = || -> Result<(), String> {
                    if !mt_shell::window_background::select_tab(&fixture.window, 0) {
                        return Err("could not select the measured tab".into());
                    }
                    fixture.window.makeKeyAndOrderFront(None);
                    fixture.window.makeFirstResponder(Some(&fixture.pane));
                    // Offscreen fixtures draw nothing without this.
                    fixture.pane.force_active_for_test();
                    pump(0.25);
                    Ok(())
                };
                select_measured()?;
                fill_shell_buffer(&fixture.pane)?;
                // The fill may still be streaming; a command typed now arms no lift.
                insert_text(&fixture.pane, "printf 'lift-%s\\n' ready\r");
                if !wait_until(5.0, || fixture.pane.buffer_occurrences_for_test("lift-ready") > 0)
                {
                    return Err("the shell never came back after filling the buffer".into());
                }
                let control = measure_sweep(&fixture.pane)?;

                if !mt_shell::window_background::select_tab(&fixture.window, 1) {
                    return Err("could not select the TUI's tab".into());
                }
                fixture.window.makeFirstResponder(Some(&*other));
                pump(0.25);
                insert_text(
                    &other,
                    &format!(
                        "command /bin/sh -c 'printf \"\\033[?1049h\"; i=0; while :; do \
                         printf \"\\033[H\\033[2Jframe %d\\n\" \"$i\"; \
                         printf \"%d\" \"$i\" > {}; i=$((i+1)); sleep 0.016; done'\r",
                        shell_quote(&counter)
                    ),
                );
                if !wait_until(3.0, || other.resize_snapshot().alternate) {
                    return Err("the repainting TUI never entered the alternate screen".into());
                }
                select_measured()?;

                let tui_before = tui_frames(&counter);
                let contended = measure_sweep(&fixture.pane)?;
                let tui_during = tui_frames(&counter) - tui_before;
                if tui_during < 30 {
                    return Err(format!(
                        "the TUI drew {tui_during} frames across the measurement; nothing \
                         was contending"
                    ));
                }

                let mut lines = Vec::new();
                let mut problems = Vec::new();
                for (idle, busy) in control.iter().zip(&contended) {
                    lines.push(format!(
                        "{} line(s): rebuilds {}→{}, dropped {}/{}→{}/{}",
                        idle.lines,
                        idle.rebuilds,
                        busy.rebuilds,
                        idle.dropped(),
                        idle.ticks,
                        busy.dropped(),
                        busy.ticks
                    ));
                    if busy.rebuilds > idle.rebuilds + CONTENTION_REBUILDS {
                        problems.push(format!(
                            "{} line(s): {} rebuilds under contention against {} idle",
                            busy.lines, busy.rebuilds, idle.rebuilds
                        ));
                    }
                    for (label, reading) in [("idle", idle), ("contended", busy)] {
                        if reading.rebuilds > reading.lines as u32 + GEOMETRY_REBUILDS {
                            problems.push(format!(
                                "{} line(s), {label}: {} rebuilds for one lift",
                                reading.lines, reading.rebuilds
                            ));
                        }
                        if reading.ticks == 0 {
                            problems.push(format!(
                                "{} line(s), {label}: no display tick landed inside the lift",
                                reading.lines
                            ));
                        } else if reading.dropped() > DROPPED_FRAMES {
                            problems.push(format!(
                                "{} line(s), {label}: {} of {} lift ticks drew nothing",
                                reading.lines,
                                reading.dropped(),
                                reading.ticks
                            ));
                        }
                    }
                }
                let summary = format!("TUI drew {tui_during} frames; {}", lines.join("; "));
                if problems.is_empty() {
                    Ok(summary)
                } else {
                    Err(format!("{}; {summary}", problems.join("; ")))
                }
            })();
            fixture.close();
            let _ = std::fs::remove_file(&counter);
            outcome
        },
    );
}
