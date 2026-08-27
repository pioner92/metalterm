#![cfg(test)]

use super::*;

/// Drives output through the whole renderer — pump, animators, row buffer — and
/// watches how far the content moves between consecutive frames.
///
/// The New line variant's feed translate exists so the eye keeps its place when a
/// line arrives: the buffer's displacement is cancelled and the cancellation eased to
/// zero. Everything below is one question asked in different circumstances — *did any
/// frame move the content more than the eased curve's own first step?* A larger jump
/// is content teleporting, whatever produced it.
///
/// Deterministic on purpose. The shell is spawned but never spoken to; every byte
/// comes from `Session::feed_bytes`, which is the reader thread's own path. Driving
/// these through a real `zsh` measured the shell's scheduling instead — and the
/// scenarios that matter here (a `clear`, a rewrap, a full screen) are exactly the
/// ones whose timing a shell will not reproduce twice.
#[cfg(test)]
struct FeedProbe {
    renderer: Renderer,
    now: f64,
    /// The absolute buffer line being watched, and where it was last frame — with
    /// the lift subtracted back out, so what is left is the part of the motion no
    /// animation accounts for.
    tracked: f64,
    last_y: Option<f64>,
    /// The block whose **drawn** row is watched, and that row's y last frame.
    ///
    /// The row buffer is what the shader reads, and it is not a pure function of the
    /// quantities `content_origin` models: the fold displacement, the input card's
    /// pin and `apply_scroll`'s incremental path all write into it. Measuring the
    /// model and calling it the picture is how a jump hides from a green test.
    tracked_block: u32,
    last_block_y: Option<f64>,
    /// How many rows that block occupied last frame. When a block gains or loses a
    /// row the row this harness watches is a different line, and comparing the two is
    /// measuring the harness rather than the feed.
    last_block_rows: usize,
    worst_block: (f64, f64),
    /// The largest step taken on a frame where **no** lift was in flight. A step the
    /// animator did not produce is a teleport whatever its size.
    unanimated: (f64, f64),
    trace: bool,
    /// The largest single-frame displacement seen, in cells, when, and what the feed
    /// and the buffer were doing on either side of it.
    worst: (f64, f64),
    worst_detail: String,
    /// Set while the harness is doing something whose motion is not the feed's.
    excluded: bool,
}

#[cfg(test)]
impl FeedProbe {
    const DT: f64 = 1.0 / 60.0;

    fn new(width: f64, height: f64) -> Option<Self> {
        let ctx = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT).ok()?;
        let mut renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).ok()?;
        renderer.resize(width, height, 2.0);
        renderer.start_clock(0.0);
        // Motion explicitly on: `Renderer::new` reads the user's own settings file, so
        // a developer with Reduce Motion enabled would otherwise be testing nothing.
        renderer.motion_enabled = true;
        renderer.motion.scale = 1.0;
        // Never poll the settings file. A reload regrids, and a regrid moves every
        // pixel this probe measures — which is how four font-size tests in this same
        // binary used to displace a page the user was reading by up to twelve cells.
        renderer.last_settings_poll = f64::INFINITY;
        let session = mt_core::Session::spawn(renderer.win_size()).ok()?;
        renderer.session = Some(session);

        let mut probe = Self {
            renderer,
            now: 0.0,
            tracked: 0.0,
            last_y: None,
            worst: (0.0, 0.0),
            tracked_block: 0,
            last_block_y: None,
            last_block_rows: 0,
            worst_block: (0.0, 0.0),
            unanimated: (0.0, 0.0),
            trace: false,
            worst_detail: String::new(),
            excluded: true,
        };
        // Let the shell's own prompt land and settle, so the only bytes after this are
        // the harness's. Nothing is written to the child, so it stays quiet.
        probe.frames(90);
        probe.reanchor();
        Some(probe)
    }

    /// One frame: the pump and every animator, exactly as the app runs them.
    fn frame(&mut self) {
        self.now += Self::DT;
        let joined = self
            .renderer
            .session
            .as_ref()
            .is_some_and(mt_core::Session::history_joins_screen);
        self.renderer.poll_session(self.now);
        self.renderer.prepare_frame_unpaced(self.now, Self::DT);
        let now_joined = self
            .renderer
            .session
            .as_ref()
            .is_some_and(mt_core::Session::history_joins_screen);
        if self.trace && joined != now_joined {
            println!(
                "  t={:.3} joins {joined} -> {now_joined} | content {} history {:.0}",
                self.now,
                self.renderer
                    .session
                    .as_ref()
                    .map_or(0, |s| s.content_rows()),
                self.renderer.scrollback_lines(),
            );
        }

        // Where the tracked line actually is, lift included — the position the user
        // sees. A frame that moves it a whole row is a step, whether a curve produced
        // it or not: an animation that fast is not smoothing anything.
        let cell = self.renderer.layout.cell_h;
        let y = self.renderer.absolute_line_y(self.tracked);
        if let Some(previous) = self.last_y {
            let jump = (y - previous).abs() / cell;
            if !self.excluded && jump > self.worst.0 {
                self.worst = (jump, self.now);
                self.worst_detail = format!(
                    "feed {:.2} history {:.0} scrollLines {} shift {:.1} anchor {:.1} \
                     cadence {:?}",
                    self.renderer.scroll.feed_offset(),
                    self.renderer.scrollback_lines(),
                    self.renderer.applied_scroll_lines,
                    self.renderer.scroll_shift,
                    self.renderer.feed_anchor_shift(),
                    self.renderer.pacer.cadence(self.now),
                );
            }
        }
        self.last_y = Some(y);

        // And the same question asked of the row that is actually drawn.
        // The block's **last** row, not its first: a block's top rows scroll off one
        // by one, so `find` hands back a different content line every time and reads
        // as a row that is standing still while the buffer moves under it. The bottom
        // row is the same line until the whole block is gone.
        let block_rows = self
            .renderer
            .rows
            .iter()
            .filter(|row| row.block == self.tracked_block && self.tracked_block != 0)
            .count();
        let same_span = block_rows == self.last_block_rows;
        self.last_block_rows = block_rows;
        if let Some(row) = self
            .renderer
            .rows
            .iter()
            .rfind(|row| row.block == self.tracked_block && self.tracked_block != 0)
            .filter(|_| same_span)
        {
            let y = f64::from(row.y);
            if let Some(previous) = self.last_block_y {
                let jump = (y - previous).abs() / cell;
                if !self.excluded && jump > self.worst_block.0 {
                    self.worst_block = (jump, self.now);
                }
                if !self.excluded
                    && !self.renderer.scroll.feed_is_animating()
                    && jump > self.unanimated.0
                {
                    self.unanimated = (jump, self.now);
                    self.worst_detail = format!(
                        "y {:.1} -> {:.1} | origin {:.1} anchor {:.1} shift {:.1} \
                         history {:.0} lines {} rows {}",
                        previous,
                        y,
                        self.renderer.content_origin(),
                        self.renderer.feed_anchor_shift(),
                        self.renderer.scroll_shift,
                        self.renderer.scrollback_lines(),
                        self.renderer.applied_scroll_lines,
                        self.renderer.layout.rows,
                    );
                }
                if self.trace && jump > 0.01 {
                    println!(
                        "  t={:.3} row.y {:8.1} step {:+.2} cells | feed {:.2} shift {:.1} \
                         anchor {:.1} history {:.0} lines {}",
                        self.now,
                        y,
                        (y - previous) / cell,
                        self.renderer.scroll.feed_offset(),
                        self.renderer.scroll_shift,
                        self.renderer.feed_anchor_shift(),
                        self.renderer.scrollback_lines(),
                        self.renderer.applied_scroll_lines,
                    );
                }
            }
            self.last_block_y = Some(y);
        } else {
            self.last_block_y = None;
        }
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.frame();
        }
    }

    /// Queues output and runs it out, including the feed lift it arms.
    ///
    /// Frames are drawn only while the **pacer** asks for them, which is how the app
    /// works and is the only way this harness can see a lift that has been armed for
    /// longer than the pacer was told to stay awake: an unpaced `for _ in 0..20` would
    /// hand it frames it would never get from a quiet shell, and the slide would
    /// finish in the test and freeze in the product.
    fn emit(&mut self, bytes: &[u8]) {
        if let Some(session) = self.renderer.session.as_mut() {
            session.feed_bytes(bytes);
        }
        // A couple of frames for the pump to see the bytes at all.
        self.frames(3);
        for _ in 0..600 {
            if self.renderer.pacer.cadence(self.now) != crate::cadence::Cadence::Active {
                break;
            }
            self.frame();
        }
        // And settle whatever the pacer has stopped paying for.
        self.frames(3);
    }

    /// Re-reads the tracked line. Used after a rewrap, where the line the harness was
    /// watching is not the same line any more.
    fn reanchor(&mut self) {
        self.tracked = self.renderer.scrollback_lines();
        self.last_y = None;
        // The newest block on screen: it stays there while short commands run below
        // it, which is exactly the content the report says jerks.
        self.tracked_block = self
            .renderer
            .rows
            .iter()
            .map(|row| row.block)
            .max()
            .unwrap_or(0);
        self.last_block_y = None;
        self.last_block_rows = self
            .renderer
            .rows
            .iter()
            .filter(|row| row.block == self.tracked_block)
            .count();
        self.excluded = false;
    }

    /// A whole command: prompt, the typed line, the run marker, its output, the exit.
    ///
    /// The OSC 133 markers are not decoration here — they move the session between
    /// Input and Output, which reserves and reclaims the dock's band, which changes
    /// the grid's row count on **every command**. That is the geometry change the feed
    /// has to absorb, and a test that skipped the markers would not exercise it.
    fn command(&mut self, typed: &str, output_lines: usize) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07");
        bytes.extend_from_slice(
            format!("\x1b]7784;buf;{};{typed}\x07", typed.chars().count()).as_bytes(),
        );
        bytes.extend_from_slice(typed.as_bytes());
        self.emit(&bytes);

        let mut run = Vec::new();
        run.extend_from_slice(b"\x1b]7784;buf;0;\x07\r\n\x1b]133;C\x07");
        for line in 0..output_lines {
            run.extend_from_slice(format!("out {line}\r\n").as_bytes());
        }
        run.extend_from_slice(b"\x1b]133;D;0\x07");
        self.emit(&run);
    }

    /// A window resize. The settle animates the rewrap from each row's own
    /// previous position — a motion measured in row space, which this harness's
    /// line-space measurement cannot see — so the rewrap itself is excluded and the
    /// tracked line re-read after it.
    fn resize(&mut self, width: f64, height: f64) {
        self.excluded = true;
        self.renderer.resize(width, height, 2.0);
        self.frames(40);
        self.reanchor();
    }

    /// Waits for the shell's own prompt, driving real frames while it comes.
    fn wait_for_shell(&mut self) {
        for _ in 0..400 {
            self.frame();
            std::thread::sleep(std::time::Duration::from_millis(4));
            if self
                .renderer
                .session
                .as_ref()
                .is_some_and(|s| s.content_rows() > 0)
            {
                break;
            }
        }
        self.frames(30);
    }

    /// Types into the real child and runs the frames its answer produces.
    fn type_command(&mut self, keys: &str) {
        let now = self.now;
        self.renderer.send_input(keys.as_bytes(), now, false);
        for _ in 0..120 {
            self.frame();
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
    }

    fn rows(&self) -> usize {
        usize::from(self.renderer.layout.rows)
    }

    /// Runs frames until the child has stopped changing the live screen.
    ///
    /// [`Self::new`] pumps ninety frames without sleeping — under twenty milliseconds
    /// of wall clock, less than a real shell takes to reach its first prompt. So
    /// whether a probe starts with the prompt on screen or with nothing at all is
    /// decided by the machine, and the prompt can land in the middle of any later
    /// measurement. Measured here: with the stock wrapper the screen held **zero**
    /// rows for the whole 0.11 s of this test, so the shell it spawns never got a word
    /// in. Waiting for the row count to hold still makes the start state one thing —
    /// the shell has said everything it is going to say — which is the state §5 is
    /// about. Bounded either way: a shell that never prints costs the 1.6 s ceiling
    /// and the test then measures the empty screen it really has.
    fn settle_shell(&mut self) {
        self.excluded = true;
        let mut last = None;
        let mut stable = 0;
        for _ in 0..400 {
            self.frame();
            std::thread::sleep(std::time::Duration::from_millis(4));
            let rows = self
                .renderer
                .session
                .as_ref()
                .map(mt_core::Session::content_rows);
            if rows == last && rows.is_some_and(|rows| rows > 0) {
                stable += 1;
                if stable >= 25 {
                    break;
                }
            } else {
                stable = 0;
                last = rows;
            }
        }
        self.reanchor();
    }

    /// §5 stated without a slack constant: the anchor holds **every** row the live
    /// screen is not using, so the feed rests on the dock rather than floating.
    ///
    /// The row count is *read*, never assumed. What is on a fresh live screen is
    /// whatever the developer's own `$SHELL` printed, and this test used to assert
    /// `gap > rows - 4` — which says "the prompt is under four rows" in the arithmetic
    /// and says nothing at all in the prose. Measured: with a four-row prompt it
    /// failed 20/20 and with a one-row prompt passed 20/20, while `blank` was
    /// `rows - used` and `scroll.position()` was zero in both — the anchor was right
    /// every time and the constant was wrong. Stating the whole equality instead is
    /// also strictly tighter: an anchor one row short passed the old form.
    ///
    /// It asserts more than the geometry, so know where to call it: the whole gap is
    /// blank only while **nothing else has spent it**, meaning `anchor_gap`'s `fill`
    /// is zero — history has none to give, or `history_joins_screen` says it may not —
    /// and `scroll.position()` is zero. Both hold at the two call sites (a session
    /// that has never scrolled; a `clear`, which cuts the screen loose from history).
    /// Somewhere scrolled back, this is the wrong question to ask.
    fn assert_on_the_dock(&self, what: &str) {
        let rows = f64::from(self.renderer.layout.rows);
        let used = f64::from(
            self.renderer
                .session
                .as_ref()
                .map_or(0, visible_feed_used_rows),
        );
        let gap = f64::from(self.renderer.feed_anchor_shift()) / self.renderer.layout.cell_h;
        assert!(
            (gap - (rows - used)).abs() < 0.01,
            "{what}: the feed is off the dock — {gap:.2} blank rows over {used} live \
             of {rows}, so {:.2} rows went somewhere else",
            rows - used - gap
        );
    }

    /// Output big enough to replace the screen. §2 degrades there by design — nothing
    /// the eye was following is still on it — so the burst itself is excluded and what
    /// is asserted is that everything *after* it is smooth again.
    fn burst(&mut self, lines: usize) {
        self.excluded = true;
        self.command("seq", lines);
        self.reanchor();
    }

    /// The property, stated exactly: **nothing moves unless a lift is moving it.**
    ///
    /// A per-frame ceiling cannot say that on its own. The lift's velocity is bounded
    /// by the animator (`scroll::the_lift_stays_under_a_row_per_frame_up_to_its_limit`)
    /// but the bound rises with the distance, so a cell count tight enough to catch a
    /// teleport of two rows would fail a legitimate seventeen-row slide. What
    /// separates the two is not how far the content went in a frame — it is whether
    /// anything was animating it.
    ///
    /// [`Self::check_tight`] is the stronger form, for the scenarios whose
    /// displacements are one or two rows.
    fn check(&self, what: &str) {
        assert!(
            self.unanimated.0 < 0.5,
            "{what}: the buffer moved {:.2} cells at t={:.2}s with no lift under it ({})",
            self.unanimated.0,
            self.unanimated.1,
            self.worst_detail
        );
    }

    /// For scenarios that only ever move the feed a row or two — where a missed lift
    /// is itself a sub-row step and the loose ceiling would not see it.
    fn check_tight(&self, what: &str) {
        self.check_within(what, 0.5);
    }

    fn check_within(&self, what: &str, cap: f64) {
        assert!(
            self.worst_block.0 < cap,
            "{what}: a drawn row moved {:.2} cells in one frame at t={:.2}s",
            self.worst_block.0,
            self.worst_block.1
        );
        assert!(
            self.worst.0 < cap,
            "{what}: the buffer moved {:.2} cells in one frame at t={:.2}s — §2's \
             lift did not cover the displacement ({})",
            self.worst.0,
            self.worst.1,
            self.worst_detail
        );
    }
}

/// A multi-line parser batch must never restart a transparent New line entrance for
/// every visible row. Under sustained output that starves the animation indefinitely:
/// the terminal looks frozen until EOF, then reveals the final screen in one frame.
#[test]
fn a_multiline_output_burst_is_visible_without_waiting_for_its_entrance() {
    let Some(mut probe) = FeedProbe::new(1200.0, 700.0) else {
        return;
    };

    let feed = |probe: &mut FeedProbe, bytes: &[u8]| {
        let before = probe.renderer.session.as_ref().unwrap().high_line();
        probe.renderer.session.as_mut().unwrap().feed_bytes(bytes);
        probe.now += FeedProbe::DT;
        probe.renderer.poll_session(probe.now);
        let after = probe.renderer.session.as_ref().unwrap().high_line();
        after - before
    };

    let one = feed(&mut probe, b"one\r\n");
    assert_eq!(one, 1, "the control did not advance by exactly one line");
    assert_ne!(
        probe.renderer.new_rows.0,
        u32::MAX,
        "sparse output lost its configured New line entrance"
    );

    let many = feed(&mut probe, b"two\r\nthree\r\nfour\r\n");
    assert!(
        many > 1,
        "the burst did not reach multiple lines in one pump"
    );
    assert_eq!(
        probe.renderer.new_rows,
        (u32::MAX, 0),
        "a multi-line burst can keep transparent entrances alive until EOF"
    );
}

/// The report through a **real shell**: `git`, then `1`, `2`, `3`, `4`, `1`, `2`.
///
/// The synthetic byte stream lands a command's output in one pump. A real `zsh` does
/// not: the prompt, the echo, the output and the next prompt arrive split across
/// however many pumps the reader thread happens to fill, each arming its own lift.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_real_shell_git_then_short_commands() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    // Let the real prompt arrive.
    probe.wait_for_shell();
    probe.type_command("git\r");
    probe.reanchor();
    println!("--- tracking block {} ---", probe.tracked_block);
    probe.trace = true;
    for command in ["1\r", "2\r", "3\r", "4\r", "1\r", "2\r"] {
        probe.type_command(command);
    }
    println!(
        "worst drawn-row step {:.2} cells at t={:.2}s",
        probe.worst_block.0, probe.worst_block.1
    );
}

/// **R0x-05 — what the e2e scroll assertion is actually measuring.**
///
/// RED-03 recorded `content moved 65.0px (expected 13.0)` — read as a mysterious 5x.
/// It is not a factor: `cell_h` is 52.0 here, the loop's step is `0.25` rows
/// (`e2e.rs:1189`), so 65.0 is `cell_h + 0.25 * cell_h` — **one whole line on top of the
/// step**, and the 5 is `1 + 1/step`. At a step of 0.5 the same event reads 3x.
///
/// The e2e assertion reads `content_origin_pixels` before and after one scroll step and
/// attributes the whole delta to the gesture. `content_origin` sums a whole-line term and
/// a sub-line term (`content_origin`, above) and the gesture moves only the sub-line one.
/// This separates them: the gesture arm reads exactly 1.00x expected on every one of 64
/// steps, in both directions, with and without a frame between — so the gesture cannot
/// produce the extra cell. The feed arm moves the same quantity by **whole multiples of
/// `cell_h` with no gesture at all**, which leaves it as the only mover standing.
#[test]
#[ignore = "diagnostic; drives a real session"]
fn probe_r0x05_feed_moves_the_quantity_the_scroll_assertion_reads() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        println!("no GPU context; skipping");
        return;
    };
    let cell_h = probe.renderer.layout.cell_h;
    for lines in [1usize, 1, 2, 4] {
        let before = probe.renderer.content_origin();
        probe.command("seq", lines);
        probe.frames(30);
        let after = probe.renderer.content_origin();
        let moved = after - before;
        println!(
            "{lines} line(s) of output, no gesture: content_origin moved {moved:+.1} px \
             = {:+.2} cells (cell_h {cell_h:.1})",
            moved / cell_h
        );
    }

    // The e2e loop's own shape: sixteen quarter-row steps each way, reading the same
    // quantity between every pair. `frames(0)` deliberately — the e2e harness does not
    // pump frames between `scroll_history_for_test` calls either.
    probe.burst(probe.rows() * 3);
    for (label, frames_between) in [("no frame between steps", 0usize), ("one frame", 1)] {
        for direction in [0.25f64, -0.25] {
            let mut worst: (f64, usize) = (1.0, 0);
            let mut steps = Vec::new();
            let mut before = probe.renderer.content_origin();
            for index in 0..16 {
                let now = probe.now;
                probe.renderer.scroll_drag(direction, now);
                for _ in 0..frames_between {
                    probe.frame();
                }
                let after = probe.renderer.content_origin();
                let moved = after - before;
                let ratio = moved / (direction * cell_h);
                steps.push(format!("{ratio:.2}"));
                if (ratio - 1.0).abs() > (worst.0 - 1.0).abs() {
                    worst = (ratio, index);
                }
                before = after;
            }
            println!(
                "{label}, {direction:+.2}/step: worst step {:.2}x expected at index {} | {}",
                worst.0,
                worst.1,
                steps.join(" ")
            );
        }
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

/// `clear` on a real shell, with no completion list in the way to swallow the keys.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_real_shell_clear() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.wait_for_shell();
    probe.type_command("git\r");
    let content = |probe: &FeedProbe| {
        probe
            .renderer
            .session
            .as_ref()
            .map_or(0, |s| s.content_rows())
    };
    println!(
        "after git    content {:2} history {:3.0} joins {}",
        content(&probe),
        probe.renderer.scrollback_lines(),
        probe
            .renderer
            .session
            .as_ref()
            .is_some_and(mt_core::Session::history_joins_screen),
    );
    probe.type_command("clear\r");
    println!(
        "after clear  content {:2} history {:3.0} joins {} anchor {:.1} rows, viewLines {}",
        content(&probe),
        probe.renderer.scrollback_lines(),
        probe
            .renderer
            .session
            .as_ref()
            .is_some_and(mt_core::Session::history_joins_screen),
        f64::from(probe.renderer.feed_anchor_shift()) / probe.renderer.layout.cell_h,
        probe.renderer.applied_scroll_lines,
    );
}

/// The completion-list report: `git`, then `git s` + Tab, then backspace it away.
///
/// The list scrolls content into history and is then erased, which leaves the *live
/// screen* sparse while the buffer is not. Prints what the bottom anchor thinks.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_completion_list_leaves_a_gap() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.wait_for_shell();
    let report = |probe: &FeedProbe, label: &str| {
        let content = probe
            .renderer
            .session
            .as_ref()
            .map_or(0, |s| s.content_rows());
        println!(
            "{label:24} rows {:2} content {:2} history {:3.0} anchor {:6.1} \
             ({:.1} rows) scrollLines {}",
            probe.renderer.layout.rows,
            content,
            probe.renderer.scrollback_lines(),
            probe.renderer.feed_anchor_shift(),
            f64::from(probe.renderer.feed_anchor_shift()) / probe.renderer.layout.cell_h,
            probe.renderer.applied_scroll_lines,
        );
        println!(
            "                         joins {}",
            probe
                .renderer
                .session
                .as_ref()
                .is_some_and(mt_core::Session::history_joins_screen)
        );
    };
    report(&probe, "fresh prompt");
    probe.type_command("git\r");
    report(&probe, "after `git`");
    probe.reanchor();
    probe.trace = true;
    probe.type_command("git s");
    probe.type_command("\t");
    report(&probe, "after Tab");
    println!(
        "  worst drawn-row step through the list {:.2} cells, unanimated {:.2}",
        probe.worst_block.0, probe.unanimated.0
    );
    for _ in 0..5 {
        probe.type_command("\x7f");
    }
    report(&probe, "after backspaces");
    probe.trace = true;
    probe.type_command("clear\r");
    report(&probe, "after clear");
}

/// The report's second form: `1`, `2`, `3` typed **fast**, over and over, so each
/// command's lift is armed while the previous one is still in flight.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_real_shell_fast_commands() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.wait_for_shell();
    probe.type_command("git\r");
    probe.reanchor();
    println!("--- tracking block {} ---", probe.tracked_block);
    probe.trace = true;
    for _ in 0..5 {
        for command in ["1\r", "2\r", "3\r"] {
            let now = probe.now;
            probe.renderer.send_input(command.as_bytes(), now, false);
            // A fast typist: the next Return lands well inside the last lift.
            for _ in 0..10 {
                probe.frame();
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
        }
    }
    for _ in 0..90 {
        probe.frame();
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    println!(
        "worst drawn-row step {:.2} cells at t={:.2}s",
        probe.worst_block.0, probe.worst_block.1
    );
}

/// The report, verbatim: `git`, then `1`, `2`, `3`, `4`, `1`, `2`.
#[test]
#[ignore = "diagnostic; prints the drawn row's y per frame"]
fn probe_git_then_short_commands() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.burst(25);
    println!("--- tracking block {} ---", probe.tracked_block);
    probe.trace = true;
    for command in ["1", "2", "3", "4", "1", "2"] {
        probe.command(command, 1);
    }
    println!(
        "worst drawn-row step {:.2} cells at t={:.2}s",
        probe.worst_block.0, probe.worst_block.1
    );
}

/// The base case: an empty terminal, one short command at a time.
///
/// The sparse-screen bottom anchor is what holds a nearly-empty feed on the dock, and
/// it is a step function of an integer row count — every row of output takes a whole
/// cell out of it at once. The lift is what turns that into a slide.
#[test]
fn short_commands_on_an_empty_terminal_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    for command in ["1", "2", "test"] {
        probe.command(command, 1);
    }
    probe.check_tight("short commands on an empty terminal");
}

/// A command whose output fills more of the screen than the anchor had left.
#[test]
fn a_long_output_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.command("git log", 8);
    probe.check("a long output");
}

/// The screen full and history behind it — the anchor is spent, so every arriving row
/// pushes a row into history instead. The displacement is the same size; its cause is
/// not, which is exactly why the lift is armed from the displacement.
#[test]
fn commands_on_a_full_screen_with_history_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 3);
    assert!(
        probe.renderer.scrollback_lines() > 0.0,
        "no history was built"
    );

    for (command, lines) in [("1", 1), ("2", 1), ("build", 6), ("test", 1)] {
        probe.command(command, lines);
    }
    probe.check("commands on a full screen");
}

/// A lift must carry the rows it is moving out of the viewport, not only translate the
/// rows that remain after the terminal model has already scrolled. With the latter shape,
/// ten new lines replace the viewport first and the positive ten-row transform then opens
/// a ten-row empty band at the top for the beginning of the animation.
#[test]
fn a_multiline_lift_keeps_the_top_edge_covered_by_history() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.settle_shell();
    let rows = probe.rows();
    probe.burst(rows * 3);
    assert_eq!(
        probe.renderer.feed_anchor_shift(),
        0.0,
        "the setup must be a full screen, not sparse-anchor motion"
    );
    assert_eq!(
        probe.renderer.scroll.feed_offset(),
        0.0,
        "the setup's lift did not settle"
    );

    let tracked = probe.renderer.scrollback_lines();
    let mut previous_y = probe.renderer.absolute_line_y(tracked);
    // This is the batching seen in the real `git` -> `ls` reproduction: two rows in
    // the first parser pump and eight in the next. The second pump must extend the same
    // lift without replacing the history rows the first pump is still carrying.
    for range in [0..2, 2..10] {
        let mut output = Vec::new();
        for line in range {
            output.extend_from_slice(format!("new {line}\r\n").as_bytes());
        }
        probe.renderer.session.as_mut().unwrap().feed_bytes(&output);
        probe.frame();

        let y = probe.renderer.absolute_line_y(tracked);
        let step = (y - previous_y).abs() / probe.renderer.layout.cell_h;
        assert!(
            step < 2.0,
            "the next parser batch jumped the old viewport {step:.2} rows"
        );
        previous_y = y;
        let (top, _) = probe.renderer.layout.feed_clip_band();
        let first_y = f64::from(probe.renderer.rows.first().expect("row buffer").y);
        assert!(
            first_y <= top + 0.5,
            "the parser batch opened the top edge: first row {first_y:.1}, clip {top:.1}"
        );
    }

    let feed = probe.renderer.scroll.feed_offset();
    assert!(
        feed > 1.0,
        "the multi-row lift was not armed: {feed:.2} rows"
    );
    assert!(
        probe.renderer.applied_scroll_lines >= feed.ceil() as usize,
        "the lift translated the new viewport without retaining its displaced history: \
         feed {feed:.2}, history rows {}",
        probe.renderer.applied_scroll_lines
    );
    let (top, _) = probe.renderer.layout.feed_clip_band();
    let first_y = f64::from(probe.renderer.rows.first().expect("row buffer").y);
    assert!(
        first_y <= top + 0.5,
        "the lift opened a visible blank band at the top: first row {first_y:.1}, \
         clip {top:.1}, feed {feed:.2}"
    );
}

/// Repeated short commands can retarget the lift faster than it settles. The policy is on
/// that accumulated backlog, not on each parser batch: ten-row batches are all individually
/// below the streaming threshold but can build a sixty-row ease whose first frame discards
/// seven or eight history rows.
#[test]
fn rapid_multiline_lifts_keep_the_full_picture_covered_without_a_retarget_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.settle_shell();
    let rows = probe.rows();
    probe.burst(rows * 3);

    let tracked = probe.renderer.scrollback_lines();
    let mut previous_y = probe.renderer.absolute_line_y(tracked);
    let mut crossed_one_viewport = false;
    for burst in 0..rows.div_ceil(10) + 3 {
        let mut output = Vec::new();
        for line in 0..10 {
            output.extend_from_slice(format!("rapid {burst}:{line}\r\n").as_bytes());
        }
        probe.renderer.session.as_mut().unwrap().feed_bytes(&output);
        probe.frame();

        let feed = probe.renderer.scroll.feed_offset();
        crossed_one_viewport |= feed > rows as f64;
        let y = probe.renderer.absolute_line_y(tracked);
        if feed > crate::scroll::FEED_SMOOTH_LINES {
            let step = (y - previous_y).abs() / probe.renderer.layout.cell_h;
            assert!(
                step < 2.0,
                "rapid retarget {burst} jumped {step:.2} rows instead of continuing the catch-up"
            );
        }
        previous_y = y;
        let (top, _) = probe.renderer.layout.feed_clip_band();
        let first_y = f64::from(probe.renderer.rows.first().expect("row buffer").y);
        assert!(
            first_y <= top + 0.5,
            "rapid output opened the top edge on burst {burst}: first row {first_y:.1}, \
             clip {top:.1}, feed {feed:.2}"
        );
    }
    assert!(
        crossed_one_viewport,
        "the test never accumulated more than its {rows}-row viewport"
    );

    // The same coverage has to hold between parser batches, while whole history rows
    // are retired one by one and only a fractional remainder is left in `scroll_shift`.
    let mut tail_frames = 0;
    while probe.renderer.scroll.feed_is_animating() && tail_frames < 120 {
        probe.frame();
        let (top, _) = probe.renderer.layout.feed_clip_band();
        let first_y = f64::from(probe.renderer.rows.first().expect("row buffer").y);
        assert!(
            first_y <= top + 0.5,
            "the catch-up tail opened the top edge on frame {tail_frames}: first row \
             {first_y:.1}, clip {top:.1}"
        );
        tail_frames += 1;
    }
    assert!(
        !probe.renderer.scroll.feed_is_animating(),
        "the accumulated lift did not settle within two seconds"
    );
}

#[test]
fn resizing_mid_lift_does_not_turn_feed_overscan_into_user_scroll() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.settle_shell();
    let rows = probe.rows();
    probe.burst(rows * 3);
    probe.renderer.session.as_mut().unwrap().feed_bytes(
        (0..10)
            .map(|line| format!("resize {line}\r\n"))
            .collect::<String>()
            .as_bytes(),
    );
    probe.frame();
    assert!(probe.renderer.scroll.feed_is_animating());
    assert!(probe.renderer.applied_feed_lines > 0);

    probe.renderer.resize(1300.0, 1600.0, 2.0);
    probe.frame();
    assert!(!probe.renderer.scroll.feed_is_animating());
    assert_eq!(probe.renderer.applied_feed_lines, 0);
    assert!(probe.renderer.scroll.is_at_bottom());
    assert_eq!(
        probe.renderer.session.as_ref().unwrap().view_offset(),
        probe.renderer.anchor_gap().1,
        "the resize adopted temporary feed history as a persistent viewport"
    );
}

#[test]
fn an_alternate_screen_round_trip_does_not_restore_feed_overscan_as_user_scroll() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.settle_shell();
    let rows = probe.rows();
    probe.burst(rows * 3);
    probe.renderer.session.as_mut().unwrap().feed_bytes(
        (0..10)
            .map(|line| format!("alternate {line}\r\n"))
            .collect::<String>()
            .as_bytes(),
    );
    probe.frame();
    assert!(probe.renderer.scroll.feed_is_animating());
    assert!(probe.renderer.applied_feed_lines > 0);

    probe
        .renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[?1049h");
    probe.frame();
    assert!(probe.renderer.alt_screen());
    probe
        .renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[?1049l");
    probe.frame();

    assert!(!probe.renderer.alt_screen());
    assert!(probe.renderer.scroll.is_at_bottom());
    assert_eq!(probe.renderer.applied_feed_lines, 0);
    assert_eq!(
        probe.renderer.session.as_ref().unwrap().view_offset(),
        probe.renderer.anchor_gap().1,
        "the alternate screen restored temporary feed history as user scroll"
    );
}

#[test]
fn disabling_motion_mid_lift_lands_transient_history_in_the_same_transaction() {
    for (field, value) in [
        (mt_core::Field::Duration, mt_core::Value::Int(0)),
        (
            mt_core::Field::ReduceMotion,
            mt_core::Value::Text(String::from("on")),
        ),
    ] {
        let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
            eprintln!("no Metal device or no shell; skipping");
            return;
        };
        probe.settle_shell();
        let rows = probe.rows();
        probe.burst(rows * 3);
        probe.renderer.session.as_mut().unwrap().feed_bytes(
            (0..10)
                .map(|line| format!("setting {line}\r\n"))
                .collect::<String>()
                .as_bytes(),
        );
        probe.frame();
        assert!(probe.renderer.scroll.feed_is_animating());
        assert!(probe.renderer.applied_feed_lines > 0);

        probe.renderer.apply_setting(field, &value);
        assert!(!probe.renderer.scroll.feed_is_animating());
        assert_eq!(probe.renderer.applied_feed_lines, 0);
        assert_eq!(
            probe.renderer.session.as_ref().unwrap().view_offset(),
            probe.renderer.anchor_gap().1,
            "{field:?} left feed overscan in the persistent viewport"
        );
    }
}

/// `clear` erases the screen without touching history, so the prompt after it re-uses
/// lines the terminal has already reached: the high-water line does not move at all
/// while the feed really does. This is the case the old row-count proxy was blindest
/// to, and everything after a `clear` has to be as smooth as everything before it.
#[test]
fn a_clear_and_the_commands_after_it_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 2);
    probe.emit(b"\x1b[H\x1b[2J");
    probe.reanchor();
    for command in ["1", "2", "test"] {
        probe.command(command, 1);
    }
    // The loose form: the first command after a clear refills the anchor's whole gap,
    // which is a real multi-row lift rather than the row-or-two the strict cap is for.
    probe.check("after a clear");
}

/// §5's anchor, in the three shapes a sparse live screen comes in.
///
/// The reported bug and its mirror image: a completion list scrolls the screen into
/// history and is then erased, leaving seven rows over a deep buffer. Holding the
/// whole gap blank pins those seven on the dock under half a window of nothing, and
/// makes the wheel feel dead because the blank is the first thing a scroll spends.
/// Dropping the gap floats them at the top with the blank *under* them, which is the
/// same complaint upside down. History fills it — except where the user asked for a
/// blank feed.
#[test]
fn the_anchor_fills_with_history_but_not_after_a_clear() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    // The live screen this measures belongs to the developer's own shell, so wait for
    // it rather than for ninety unpaced frames. Without this the test asserts against
    // whichever half-landed prompt the machine happened to produce.
    probe.settle_shell();
    let rows = probe.rows();

    // A session that has never scrolled sits on the dock, gap and all. §5's case.
    probe.assert_on_the_dock("a fresh session");

    // Fill the screen and push a good deal into history.
    probe.burst(rows * 3);
    assert_eq!(
        probe.renderer.feed_anchor_shift(),
        0.0,
        "a full screen should hold no gap at all"
    );

    // A completion list closing: erase everything below a row partway down, which is
    // what leaves the live screen sparse over a buffer that is not.
    probe.emit(format!("\x1b[{};1H\x1b[J", rows / 3).as_bytes());
    assert_eq!(
        probe.renderer.feed_anchor_shift(),
        0.0,
        "the gap was left blank while history could have filled it"
    );
    assert!(
        probe.renderer.applied_scroll_lines > 0,
        "no history was pulled in to fill the gap"
    );

    // `clear` is the opposite instruction: the blank is the point.
    probe.emit(b"\x1b[H\x1b[2J");
    assert_eq!(
        probe.renderer.applied_scroll_lines, 0,
        "`clear` put the history it was asked to hide straight back on screen"
    );
    probe.assert_on_the_dock("`clear`");
}

/// RD-01, at the layer the owner sees it: **where the bottom stop is** after a TUI
/// repaints the whole screen.
///
/// The report — content above the frame hidden after a window resize, all of it back
/// on one pixel of scroll, hidden again at the bottom stop — is `anchor_gap` returning
/// `(gap blank, 0 fill)` where it owes `(0 blank, gap fill)`. Nothing is lost at any
/// point: the buffer holds the same lines either way, which is why a scroll reveals
/// them, and why the split is the thing to assert rather than the text.
///
/// The byte shape is measured, not invented — `CUP home`, `EL 2` + `CUD 1` down the
/// screen, frame redrawn from row 0, which is what `claude` emits on `SIGWINCH`.
/// A one-row error in the split is a visible band of blank, so this asserts equality.
#[test]
fn a_tui_repaint_leaves_the_bottom_stop_showing_history_not_blank() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.settle_shell();
    let rows = probe.rows();

    probe.burst(rows * 3);
    let history = probe.renderer.scrollback_lines();
    assert!(
        history > 0.0,
        "nothing in history for the anchor to fill with"
    );

    let mut repaint = b"\x1b[H".to_vec();
    for _ in 0..rows {
        repaint.extend_from_slice(b"\x1b[2K\x1b[1B");
    }
    repaint.extend_from_slice(b"\x1b[H");
    for line in 0..6 {
        repaint.extend_from_slice(format!("frame row {line}\r\n").as_bytes());
    }
    probe.emit(&repaint);

    let used = usize::from(probe.renderer.session.as_ref().map_or(0, feed_used_rows));
    let gap = rows - used;
    assert!(
        gap > 0,
        "the repaint left no gap ({used} of {rows} rows used), so the anchor is not \
         under test at all"
    );
    assert!(
        history >= gap as f64,
        "history ({history}) is shallower than the gap ({gap}), so a zero fill would \
         be honest rather than the defect"
    );

    // The bottom stop: the view has not been scrolled, so this is `p = 0`.
    assert_eq!(
        probe.renderer.scroll.position(),
        0.0,
        "not at the bottom stop"
    );
    let (blank, fill) = probe.renderer.anchor_gap();
    assert_eq!(
        (blank, fill),
        (0.0, gap),
        "at the bottom stop the anchor held {blank} rows blank and filled {fill} from \
         a {history}-line history; the repaint's `EL 2` on row 0 was read as `clear` \
         and the content above the frame is hidden until the view moves (RD-01)"
    );
}

/// A resize on an empty viewport, then the same commands.
#[test]
fn a_resize_with_an_empty_viewport_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.resize(1100.0, 1300.0);
    for command in ["1", "2"] {
        probe.command(command, 1);
    }
    probe.check_tight("after a resize with an empty viewport");
}

/// The reported scenario: a long output, a resize, then short commands.
///
/// Measured before the fix, on a real shell: the buffer teleported **4.00 cells** on
/// each short command, and 4.30 on one where the anchor moved the other way. §2's lift
/// was armed from the terminal's high-water line and the anchor's row count — two
/// proxies, neither of which is the displacement.
#[test]
fn a_resize_after_a_long_output_then_short_commands_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 2);
    probe.resize(1100.0, 1200.0);
    for command in ["1", "2", "test"] {
        probe.command(command, 1);
    }
    probe.check_tight("a resize after a long output");
}

/// Growing the window is the other direction: rows appear, the anchor takes them back
/// and the feed is pushed *down*. A lift that could only ever slide upward left this
/// as a teleport.
#[test]
fn a_window_that_grows_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1000.0, 900.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.command("seq", 6);
    probe.resize(1400.0, 1500.0);
    for command in ["1", "2"] {
        probe.command(command, 1);
    }
    probe.check("a window that grows");
}

/// The find panel is chrome over the grid, and `⌘F` must not move the feed under it.
#[test]
fn opening_and_closing_find_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.command("seq", 6);
    probe.reanchor();

    let now = probe.now;
    probe.renderer.toggle_overlay(overlay::Kind::Find, now);
    probe.frames(30);
    let dump = |probe: &FeedProbe, label: &str| {
        println!(
            "{label:12} rows {:2} origin {:8.1} anchor {:6.1} shift {:6.1} history {:3.0} \
             lines {} rowsLen {}",
            probe.renderer.layout.rows,
            probe.renderer.content_origin(),
            probe.renderer.feed_anchor_shift(),
            probe.renderer.scroll_shift,
            probe.renderer.scrollback_lines(),
            probe.renderer.applied_scroll_lines,
            probe.renderer.rows.len(),
        );
        println!(
            "             row0.y {:.1} tracked.y {:?} focus {} hidden {}",
            probe.renderer.rows.first().map_or(0.0, |r| f64::from(r.y)),
            probe
                .renderer
                .rows
                .iter()
                .rfind(|r| r.block == probe.tracked_block)
                .map(|r| r.y),
            probe.renderer.overlay_has_focus(),
            probe
                .renderer
                .rows
                .iter()
                .filter(|r| r.packed & row_flags::FOLD_ALPHA_MASK == 0)
                .count(),
        );
    };
    dump(&probe, "before find");
    let now = probe.now;
    probe.renderer.toggle_overlay(overlay::Kind::Find, now);
    probe.frames(30);
    probe.command("1", 1);
    probe.check("opening and closing find");
}

/// Output arriving while the user is **scrolled back** must not move what they are
/// reading — by a jerk or by a slide. `follow_history` exists to hold that content
/// perfectly still, and §2's lift is a live-bottom behaviour.
///
/// Measured: the displacement here already comes out as zero on its own, because the
/// viewport moves by exactly what history gained and the two cancel inside
/// `content_origin`. The guard on the arming is belt to that brace — this test pins the
/// behaviour the user cares about, not the guard.
///
/// **Not by way of `follow_history`, which has no production caller**: DOC-06's census
/// reproduces on today's tree — the definition (`scroll.rs:256`), its own two tests, one
/// sibling doc comment and the comments here are all of it (backlog R0x-04). The
/// sentence above used to name it as the mechanism; it is not one.
#[test]
fn output_while_scrolled_back_never_moves_the_page() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 3);

    // Back into history, well clear of the live bottom.
    let now = probe.now;
    probe.renderer.scroll_drag(12.0, now);
    probe.frames(20);
    assert!(
        !probe.renderer.scroll.is_at_bottom(),
        "the view never left the bottom"
    );
    probe.reanchor();
    let anchored_at = probe.renderer.absolute_line_y(probe.tracked);

    for (command, lines) in [("1", 1), ("2", 3)] {
        probe.command(command, lines);
    }

    let moved = (probe.renderer.absolute_line_y(probe.tracked) - anchored_at).abs()
        / probe.renderer.layout.cell_h;
    assert!(
        moved < 0.02,
        "output moved the page being read by {moved:.2} cells"
    );
    probe.check_tight("output while scrolled back");
}

/// A history suggestion is shell state drawn in the dock, and long ones wrap the
/// editor across rows: the live input span grows, the anchor gives rows up, and the
/// feed moves without a single line of output arriving.
#[test]
fn suggestions_long_and_short_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    // The prelude's own arrival is not what this scenario is about.
    probe.burst(6);

    probe.emit(b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07");
    for typed in [
        "g",
        "gi",
        "git c",
        "git commit --amend --no-edit --allow-empty",
    ] {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(
            format!("\x1b]7784;buf;{};{typed}\x07", typed.chars().count()).as_bytes(),
        );
        bytes.extend_from_slice(b"\r\x1b[K");
        bytes.extend_from_slice(typed.as_bytes());
        probe.emit(&bytes);
    }
    // The loose ceiling, not the strict one: a suggestion long enough to wrap puts the
    // editor on a second row, so the feed genuinely moves two rows and its curve peaks
    // where a two-row lift peaks. `scroll::the_lift_stays_under_a_row_per_frame_up_to_
    // its_limit` is what bounds that; here the question is only whether anything moves
    // that the lift did not produce.
    probe.check("typing with suggestions");
}

impl Renderer {
    /// Where an absolute line of the buffer sits on screen, device pixels.
    ///
    /// The one quantity a "does the feed move smoothly" question is actually about: a
    /// line's y is its distance from the first visible line, plus the two offsets the
    /// renderer adds to every row — the scroll animator's sub-line shift (which
    /// carries §2's feed lift) and the sparse-screen bottom anchor. A frame-to-frame
    /// jump in this is content teleporting, whatever produced it.
    fn absolute_line_y(&self, line: f64) -> f64 {
        let visible_index = line - self.scrollback_lines() + self.applied_scroll_lines as f64;
        visible_index * self.layout.cell_h + self.scroll_shift + f64::from(self.feed_anchor_shift())
    }
}
