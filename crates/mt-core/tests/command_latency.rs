//! A group of ordinary commands finishes well inside a budget, in a session that has just
//! started — the "does the terminal feel slow right after launch" question, as a bound that
//! can go red.
//!
//! ```text
//! cargo test -p mt-core --test command_latency -- --test-threads=1 --nocapture
//! ```
//!
//! # What is timed, and why it is a budget rather than a benchmark
//!
//! Each command is timed from the bytes being written to the pty to the pump in which its
//! OSC 133 block reports an exit code — the whole round trip, including the child's own
//! runtime. That number therefore contains `node`'s startup as well as ours, and METHOD §9
//! forbids reading a wall clock on a shared machine as a performance figure.
//!
//! So this is not a benchmark and the number is not compared against a previous run. It is
//! a **budget**: `MT_CMD_BUDGET_MS`, 500 ms by default, against commands that really cost
//! single-digit milliseconds. Twenty to a hundred times the true cost is not a measurement
//! of speed, it is a bound on *not being broken* — a lost wakeup in the pty reader, a stall
//! behind backpressure, an integration that re-sources itself per prompt. Those move a 5 ms
//! command past 500 ms on any machine, loaded or idle, and nothing else does.
//!
//! # The control, without which this file would pass forever
//!
//! METHOD §6: a budget nothing can exceed is `0 vs 0`. If the completion detection below
//! ever silently stops working — a block that never gets its exit code read as "finished
//! instantly" — every command would come in at zero and the file would stay green while
//! measuring nothing. So the first thing it does is run `sleep` against a deliberately tiny
//! budget and require the verdict to be **over**. A run in which the control comes in under
//! budget is a broken harness, and it fails here rather than passing quietly.
//!
//! The control is `sleep 0.15` against 50 ms rather than the more obvious `sleep 0.8`
//! against 500 ms: it goes red on exactly the same failures and costs a fifth of the time.
//!
//! # The shell is pinned, and it is deliberately a bare one
//!
//! [`Session::spawn`] execs `$SHELL`, so this binary sets it — process-wide, which is why
//! this file holds **one** `#[test]`, for the reason `shell_command.rs` gives.
//!
//! It does *not* install [`ShellSettings::UserConfig`]. That switch is what would let a
//! `shell.command` in a settings file pin the program, but it is also what makes
//! `user_startup_dir` (`pty.rs`) hand the shell the developer's real `~/.zshrc` — and a
//! budget measured through somebody's oh-my-zsh or powerlevel10k measures their prompt
//! framework. It installs [`ShellSettings::Defaults`] instead, which points `ZDOTDIR` at an
//! empty directory: a bare zsh, the same on this machine and on a runner. Installing it
//! rather than leaving it undeclared is `R3e-04` — the two spawn identically, but only the
//! declared one says the bare shell was the intention.
//!
//! # Which commands are asserted
//!
//! Eight that macOS always has, plus `node -v` when there is a `node`. A missing binary
//! prints `not on PATH — no reading` and is **not** phrased as a skip: `; skipping` is the
//! string `xtask/src/gate.rs` classifies, and "no node" belongs to no capability it knows,
//! so a skip-shaped message would turn this into an unclassified skip and fail the gate.
//!
//! Each one's **exit code** is asserted beside its time, and `false` is in the group for
//! that alone. The time is only this command's time if the block it was read from is this
//! command's block, and on a machine carrying both `node` and `brew` every other expected
//! code is zero — a run of identical answers that a match off by one against the following
//! prompt would satisfy just as well. `false` breaks the run, so the sequence of codes is a
//! fact about the group that only the right alignment reproduces.
//!
//! `MT_CMD_LATENCY_FULL=1` adds a second pass and prints cold-vs-warm per command. It is an
//! env flag rather than a second `#[test]` because `$SHELL` is process-wide and libtest runs
//! a binary's tests in parallel threads.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mt_core::{GridSource, Session, ShellSettings, WinSize, set_shell_settings};

/// The budget every asserted command is held to.
const DEFAULT_BUDGET_MS: u64 = 500;

/// The control's budget. Small on purpose: see this file's header.
const CONTROL_BUDGET_MS: u64 = 50;

/// What the control sleeps for. Must exceed `CONTROL_BUDGET_MS` by enough that scheduling
/// noise cannot close the gap.
const CONTROL_SLEEP: &str = "0.15";

/// How long a single command may take before the harness gives up on it entirely. This is
/// not the budget — it is the point at which we stop waiting and report a hang.
const HARD_TIMEOUT: Duration = Duration::from_secs(20);

fn budget_ms() -> u64 {
    std::env::var("MT_CMD_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_BUDGET_MS)
}

/// One visible row as text, trailing blanks trimmed.
fn row_text(session: &Session, row: u16) -> String {
    let term = session.term();
    let mut out = String::new();
    for col in 0..term.cols() {
        match term.cell(col, row) {
            Some(cell) if cell.ch != '\0' => out.push(cell.ch),
            _ => out.push(' '),
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn screen_text(session: &Session) -> String {
    (0..session.term().rows())
        .map(|row| row_text(session, row))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether `name` resolves to an executable file on `PATH`.
///
/// Done here rather than by asking the shell, so that a missing binary is known *before* a
/// reading is taken and can be reported as an absence rather than as a fast failure. The
/// shell inherits this process's `PATH`, so the two agree by construction.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let candidate = dir.join(name);
        let executable = std::fs::metadata(&candidate)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        executable.then_some(candidate)
    })
}

/// What a command's exit code has to be.
///
/// Asserted, and not for its own sake: an exit code that matches is how this file knows the
/// time it just took belongs to the command it just typed. Match the wrong block — off by
/// one against the prompt that follows — and `which brew` on a machine without brew reports
/// zero, which nothing else here would notice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Expect {
    Zero,
    NonZero,
}

impl Expect {
    fn satisfied_by(self, code: Option<i32>) -> bool {
        match (self, code) {
            (Expect::Zero, Some(0)) => true,
            (Expect::NonZero, Some(c)) => c != 0,
            _ => false,
        }
    }
}

/// What one command's round trip produced.
struct Reading {
    /// Write-to-exit-code, in milliseconds.
    elapsed_ms: f64,
    exit_code: Option<i32>,
}

/// A session, its clock, and the bookkeeping a round trip needs.
struct Harness {
    session: Session,
    /// `pump` takes milliseconds; feeding it real elapsed time keeps `CommandBlock`'s own
    /// `duration_ms` honest as well as ours.
    started: Instant,
}

impl Harness {
    fn now_ms(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn pump(&mut self) {
        let now = self.now_ms();
        let _ = self.session.pump(now);
    }

    /// Pumps until `f` is satisfied, or the hard timeout passes. Returns whether it was.
    fn pump_until(&mut self, timeout: Duration, mut f: impl FnMut(&Session) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump();
            if f(&self.session) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            // Short enough not to quantise a millisecond reading, long enough that waiting
            // for a command does not spin a core flat out.
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// The block the shell is currently prompting in — the one a command typed now lands in.
    fn open_block(&self) -> Option<u32> {
        self.session.command_blocks().last().map(|b| b.id)
    }

    fn block_finished(session: &Session, id: u32) -> Option<Option<i32>> {
        session
            .command_blocks()
            .find(|b| b.id == id)
            .filter(|b| b.is_complete())
            .map(|b| b.exit_code)
    }

    /// Waits for the shell's first prompt: OSC 133 `A` then `B`, which zsh emits from
    /// `precmd`, so its arrival means the rc file has returned and ZLE is accepting input.
    fn wait_for_first_prompt(&mut self, timeout: Duration) -> bool {
        self.pump_until(timeout, |s| {
            s.command_blocks()
                .last()
                .is_some_and(|b| b.input_start.is_some())
        })
    }

    /// Types `cmd`, waits for its block to report an exit code, and times the round trip.
    fn run(&mut self, cmd: &str) -> Option<Reading> {
        let id = self.open_block()?;
        let started = Instant::now();
        if !self.session.write(format!("{cmd}\r").as_bytes()) {
            return None;
        }
        let mut exit_code = None;
        let finished = self.pump_until(HARD_TIMEOUT, |s| match Self::block_finished(s, id) {
            Some(code) => {
                exit_code = code;
                true
            }
            None => false,
        });
        if !finished {
            return None;
        }
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        // Let the next prompt's A/B arrive, or the next command has no open block to land
        // in and would be timed against the one that just closed.
        self.pump_until(Duration::from_secs(5), |s| {
            s.command_blocks()
                .last()
                .is_some_and(|b| b.id != id && b.input_start.is_some())
        });
        Some(Reading {
            elapsed_ms,
            exit_code,
        })
    }
}

/// The group, and what each command's exit code has to be on this machine.
///
/// `which` runs whether or not its argument resolves, so the two lookups are always timed;
/// only their exit codes depend on what is installed, and that dependency is the point — it
/// is a fact about *this* machine that a mismatched block could not reproduce.
///
/// `node -v` joins only when there is a `node`. Its absence is printed as an absence, never
/// as `; skipping`: that string is what `xtask/src/gate.rs` classifies, and "no node"
/// belongs to no capability it knows, so a skip-shaped line would fail the gate.
fn group() -> Vec<(String, Expect)> {
    let found = |name: &str| {
        if on_path(name).is_some() {
            Expect::Zero
        } else {
            Expect::NonZero
        }
    };
    let mut group: Vec<(String, Expect)> = vec![
        ("true".into(), Expect::Zero),
        // Between two zeroes on purpose. With `brew` and `node` both installed every other
        // expectation is `Zero`, and a run of identical answers cannot catch a block match
        // that is off by one against the prompt that follows. Alternating breaks that.
        ("false".into(), Expect::NonZero),
        ("pwd".into(), Expect::Zero),
        ("/bin/echo mt-probe".into(), Expect::Zero),
        ("command -v sh".into(), Expect::Zero),
        ("/bin/date +%s".into(), Expect::Zero),
        ("which node".into(), found("node")),
        ("which brew".into(), found("brew")),
    ];
    if on_path("node").is_some() {
        group.push(("node -v".into(), Expect::Zero));
    }
    group
}

#[test]
fn a_group_of_ordinary_commands_finishes_inside_its_budget() {
    if !std::path::Path::new("/bin/zsh").exists() {
        eprintln!("no /bin/zsh shell; skipping");
        return;
    }
    // SAFETY: single-threaded — this binary holds exactly one test, for this reason.
    unsafe { std::env::set_var("SHELL", "/bin/zsh") };
    // Said out loud rather than left undeclared. `R3e-04`: an entry point that spawns
    // without installing anything gets the defaults *and* a warning, because the defaults
    // it got are indistinguishable from the defaults it meant. This one means them — the
    // bare `ZDOTDIR` is the whole reason the budget below is a reading of our path and not
    // of the developer's prompt framework.
    set_shell_settings(ShellSettings::Defaults);

    let size = WinSize {
        cols: 80,
        rows: 24,
        width_px: 640,
        height_px: 384,
    };
    let Ok(session) = Session::spawn(size) else {
        eprintln!("no shell; skipping");
        return;
    };
    let mut h = Harness {
        session,
        started: Instant::now(),
    };

    let launch = Instant::now();
    assert!(
        h.wait_for_first_prompt(Duration::from_secs(20)),
        "the shell never reached its first prompt mark, so nothing below is a reading of \
         command latency; the screen said:\n{}",
        screen_text(&h.session)
    );
    let to_prompt_ms = launch.elapsed().as_secs_f64() * 1000.0;

    let budget = budget_ms();

    // ---------------------------------------------------------------- the control ---
    //
    // METHOD §6. Before any verdict is believed, one command that *must* come in over
    // budget has to be seen doing so. If this passes, the completion detection above is
    // reporting an instant finish and every reading below is a zero.
    let control = h
        .run(&format!("sleep {CONTROL_SLEEP}"))
        .expect("the control command never finished — the harness is not reading completions");
    eprintln!(
        "control: `sleep {CONTROL_SLEEP}` took {:.1} ms against a {CONTROL_BUDGET_MS} ms \
         budget (must be over)",
        control.elapsed_ms
    );
    assert!(
        control.elapsed_ms > CONTROL_BUDGET_MS as f64,
        "the control slept for {CONTROL_SLEEP}s and was measured at {:.1} ms, inside a \
         {CONTROL_BUDGET_MS} ms budget — the timing below cannot go red, so it witnesses \
         nothing (METHOD §6)",
        control.elapsed_ms
    );

    // ------------------------------------------------------------- the real group ---
    let mut over: Vec<String> = Vec::new();
    let mut readings: Vec<(String, f64)> = Vec::new();
    let mut first_command_ms = None;

    let group = group();

    for (cmd, expect) in &group {
        let reading = h
            .run(cmd)
            .unwrap_or_else(|| panic!("`{cmd}` never finished within {HARD_TIMEOUT:?}"));
        first_command_ms.get_or_insert(reading.elapsed_ms);
        eprintln!(
            "  {cmd:<20} {:>7.1} ms   exit {:?}",
            reading.elapsed_ms, reading.exit_code
        );
        assert!(
            expect.satisfied_by(reading.exit_code),
            "`{cmd}` reported exit {:?} where this machine requires {expect:?} — the timing \
             above was taken against the wrong command block, so it is somebody else's number",
            reading.exit_code
        );
        if reading.elapsed_ms > budget as f64 {
            over.push(format!("`{cmd}` {:.1} ms", reading.elapsed_ms));
        }
        readings.push((cmd.clone(), reading.elapsed_ms));
    }

    if on_path("node").is_none() {
        eprintln!("  node -v              not on PATH — no reading");
    }
    if on_path("brew").is_none() {
        eprintln!("  (no brew: `which brew` was timed anyway, and required to report failure)");
    }

    eprintln!(
        "shell reached its first prompt in {to_prompt_ms:.1} ms; first command afterwards \
         {:.1} ms; budget {budget} ms",
        first_command_ms.unwrap_or(f64::NAN)
    );

    assert!(
        over.is_empty(),
        "{} of {} commands exceeded the {budget} ms budget: {}. These cost single-digit \
         milliseconds when the session is healthy, so a figure this far out is a stall, not \
         a slow machine — raise `MT_CMD_BUDGET_MS` only if you have established otherwise.",
        over.len(),
        group.len(),
        over.join(", ")
    );

    // The output really reached the grid, not just the markers. A completion detected off
    // OSC 133 alone would survive a session that dropped every byte in between.
    let screen = screen_text(&h.session);
    assert!(
        screen.contains("mt-probe"),
        "`/bin/echo mt-probe` finished inside its budget but its output never reached the \
         grid, so what was timed is the marker and not the command; the screen said:\n{screen}"
    );

    if std::env::var("MT_CMD_LATENCY_FULL").is_ok() {
        eprintln!("cold vs warm, same session:");
        for (cmd, cold) in &readings {
            let warm = h.run(cmd).map(|r| r.elapsed_ms);
            match warm {
                Some(warm) => eprintln!("  {cmd:<20} cold {cold:>7.1} ms   warm {warm:>7.1} ms"),
                None => eprintln!("  {cmd:<20} cold {cold:>7.1} ms   warm  (never finished)"),
            }
        }
    }

    h.session.close();
}
