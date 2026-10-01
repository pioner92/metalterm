//! The gate: one definition of what has to run, executed identically by CI and by hand.
//!
//! # Why this exists rather than a bare `cargo test` in a workflow
//!
//! Most of this suite decides at runtime whether it can do its job, and when it cannot it
//! prints a line and returns. Measured 2026-08-15 on the developer's machine: with the GPU
//! context made to fail, **156 tests returned without testing anything and every libtest
//! binary still reported `ok`** — 1578 passed, 0 failed, the same summary as a healthy run.
//! A workflow that runs `cargo test` and reads the exit code would have gone green over it.
//!
//! Two consequences, and both are load-bearing:
//!
//! 1. **`--nocapture` is not a debugging flag here, it is the only signal.** libtest
//!    swallows a skipped test's `eprintln!` and prints `ok`. Without `--nocapture` there is
//!    no difference in the output between a test that ran and a test that gave up. The
//!    oracle's own tallies (our bugs / known / one-sided) print the same way.
//! 2. **A skip is a failure unless somebody wrote down that it was expected.** Any skip
//!    whose capability was not named in `--waive` fails the gate. A waived one still
//!    cannot report PASSED: the verdict becomes PARTIAL and names what did not run.
//!
//! So the gate never has to predict what a given machine can do. It measures, and it says.
//!
//! # Usage
//!
//! ```text
//! cargo xtask gate                            # every step, no waivers
//! cargo xtask gate --waive model:other-shell  # a machine without fish installed
//! cargo xtask gate --waive gpu                # same capability in every step
//! cargo xtask gate model render               # named steps only
//! cargo xtask gate --list
//! ```
//!
//! A waiver is `capability` or `step:capability`. Prefer the scoped form: `other-shell` is
//! one skip in `model` and five possible ones in `render`, and a waiver written for the
//! first should not quietly cover the second.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// A thing the environment either provides or does not. Skip messages are sorted into
/// these, and the sorting is the whole verdict.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cap {
    /// `GpuContext::new` / `Gpu::new` returned `Err` — no Metal device, no command queue,
    /// or no `default.metallib`. Every GPU-shaped skip guard in the suite discriminates on
    /// exactly that `Err` and cannot tell those causes apart.
    Gpu,
    /// `Session::spawn` failed, or the shell never got far enough to be observed.
    Shell,
    /// A shell that is not the developer's — its absence is not a defect.
    OtherShell,
    /// A font or glyph the host does not carry.
    Fonts,
    /// A command-line tool the test shells out to.
    Tool,
    /// The Zig 0.15.2 toolchain the third-lineage oracle needs. Its own capability rather
    /// than `Tool` because it is the one a CI runner is expected not to have: waiving `tool`
    /// there would also waive `git`, and the point of R2x-07 is that this particular absence
    /// stops being invisible.
    Zig,
    /// Anything the table below has not learned to name yet. Never silently tolerated.
    Unclassified,
}

impl Cap {
    fn name(self) -> &'static str {
        match self {
            Cap::Gpu => "gpu",
            Cap::Shell => "shell",
            Cap::OtherShell => "other-shell",
            Cap::Fonts => "fonts",
            Cap::Tool => "tool",
            Cap::Zig => "zig",
            Cap::Unclassified => "unclassified",
        }
    }

    fn parse(s: &str) -> Option<Cap> {
        Some(match s {
            "gpu" => Cap::Gpu,
            "shell" => Cap::Shell,
            "other-shell" => Cap::OtherShell,
            "fonts" => Cap::Fonts,
            "tool" => Cap::Tool,
            "zig" => Cap::Zig,
            "unclassified" => Cap::Unclassified,
            _ => return None,
        })
    }
}

/// Which capability a skip message belongs to.
///
/// Order matters. `"no Metal device or no shell; skipping"` matches both, and is charged to
/// `Gpu` — the harder of the two to provide, so waiving `shell` alone can never quietly
/// absorb a machine that also has no GPU.
fn classify(reason: &str) -> Cap {
    let r = reason.to_ascii_lowercase();
    let has = |n: &str| r.contains(n);
    if has("metal device") || has("no renderer") || has("timestamp counter") || has("no tic") {
        Cap::Gpu
    } else if has("fish") || has("no bash") || has("not zsh") || has("nushell") || r == "no nu" {
        Cap::OtherShell
    } else if has("font") || has("emoji") || has("cjk") || has("combining acute") {
        Cap::Fonts
    } else if has("zig") || has("libghostty") {
        Cap::Zig
    } else if has("git") || has("no writable temp dir") {
        Cap::Tool
    } else if has("shell") || has("prompt") {
        Cap::Shell
    } else {
        Cap::Unclassified
    }
}

/// One command, run exactly as written. The string is what the gate prints and what a
/// developer pastes into a terminal to reproduce a verdict — there is no hidden assembly.
struct Step {
    name: &'static str,
    /// What this step is for, in the report the gate prints.
    what: &'static str,
    /// Capabilities this step is *known* to need, from reading the source. Documentation:
    /// the verdict is driven by the skips actually observed, never by this list.
    needs: &'static [Cap],
    cmd: &'static str,
}

/// `--no-fail-fast` everywhere: a gate that stops at the first red tells you one thing when
/// it could have told you five.
const STEPS: &[Step] = &[
    Step {
        name: "seam",
        what: "the model/renderer seam watchdog — fails if mt-gpu or mt-shell names `Term` again",
        needs: &[],
        cmd: "cargo test -p mt-gpu --test seam --no-fail-fast -- --nocapture",
    },
    Step {
        // The RSS soak is lifted out: its own doc makes `--test-threads=1` mandatory
        // (METHOD §7 — a sibling's allocations once turned +4 MB into +651 MB), and this
        // step runs parallel. Not skipped: `--skip` here plus the serial `stress` step
        // below is the same coverage, minus the reading the soak's contract forbids. R8-01.
        //
        // The command-latency budget is lifted out for the same reason, into `cmd-latency`
        // below. It holds ordinary commands (`true`, `node -v`) to 500 ms, which is a
        // hundred times their real cost and therefore a bound on *not being broken* rather
        // than a benchmark — but only when the machine is not running the other 690 tests
        // of this step beside it. Measured here it would read their contention as the
        // shell's latency, which is METHOD §9 exactly. Not skipped in the sense the gate
        // penalises: it runs in full, serially, one step further down, and CI names it.
        name: "model",
        what: "mt-core and mt-atlas: VT semantics, history, reflow, glyph keys",
        needs: &[Cap::Shell],
        cmd: "cargo test -p mt-core -p mt-atlas --no-fail-fast -- --nocapture \\
              --skip sustained_output_does_not_grow_memory_after_warm_up \\
              --skip a_group_of_ordinary_commands_finishes_inside_its_budget",
    },
    Step {
        name: "render",
        what: "mt-gpu: grid, overlay, golden pixels, and the FeedProbe continuity probes",
        needs: &[Cap::Gpu, Cap::Shell],
        cmd: "cargo test -p mt-gpu --no-fail-fast -- --nocapture",
    },
    Step {
        // The crash-report test is lifted out and run in its own process below. It is not
        // skipped: `--skip` here plus `crash-report` there is the same coverage, minus the
        // one race. See that step for the mechanism.
        name: "shell-unit",
        what: "mt-shell unit tests (AppKit types, no window)",
        needs: &[Cap::Gpu, Cap::Shell],
        cmd: "cargo test -p mt-shell --lib --no-fail-fast -- --nocapture \
              --skip diag::tests::a_panic_writes_a_crash_report_naming_the_build",
    },
    Step {
        // `diag.rs:250` puts the report directory at `temp_dir()/mt-diag-$PID`, so the
        // filename collision that makes this test flake is strictly between *threads of one
        // binary*: another `#[should_panic]` firing in the same second overwrites the report
        // this test then fails to find. Its own process removes the cause by construction —
        // no other thread has the hook installed — rather than hiding the symptom. The
        // alternative, `--skip` and nothing else, would have thrown the coverage away.
        name: "crash-report",
        what: "the panic hook actually writes a crash report — alone, because the race is intra-process",
        needs: &[],
        cmd: "cargo test -p mt-shell --lib --no-fail-fast -- --nocapture \
              --exact diag::tests::a_panic_writes_a_crash_report_naming_the_build",
    },
    Step {
        name: "appkit",
        what: "background AppKit windows, panes, selectors, close sheets and restoration",
        needs: &[Cap::Gpu, Cap::Shell],
        cmd: "cargo test -p mt-shell --test e2e --test pane_lifecycle --test context_menu --test tab_title \
              --test close_confirmation --test window_restoration --test nushell_e2e \
              --test retirement_lifecycle --test pending_tab_lifecycle --test native_drag_end \
              --test tab_regressions \
              --test tab_visuals --test tab_switch_presentation --test overlay_ime \
              --no-fail-fast -- --nocapture",
    },
    Step {
        // A unit test can pin drawable ownership and pool depth, but only a visible,
        // optimized app can prove that the main thread is not waiting several milliseconds
        // inside an otherwise correct frame. Five short samples make the intermittent
        // e9caec8 regression deterministic: its median was 5.519 ms here versus 0.053 ms
        // after restoring the Metal-owned drawable path.
        name: "frame-pacing",
        what: "foreground release frame cost and 60 Hz cadence with Settings over an active terminal",
        needs: &[Cap::Gpu, Cap::Shell],
        cmd: "sh scripts/check-frame-pacing.sh",
    },
    Step {
        // The direct PTY write and compositor path are both latency-sensitive. The test
        // drives one real NSEvent at a time on a forced 60 Hz display, refuses partial
        // populations/fallback writes/invalid Metal timestamps, and keeps p99 in view.
        // One hundred samples are the minimum population in which p99 names a real tail
        // sample rather than an interpolation.
        name: "input-latency",
        what: "foreground release NSEvent-to-compositor latency and the direct PTY write path at 60 Hz",
        needs: &[Cap::Gpu, Cap::Shell],
        cmd: "sh scripts/check-input-latency.sh",
    },
    Step {
        // Delivery is an opt-in main-run-loop timer, and every measured clock starts inside
        // `open_tab`. Menu and Command-T routing are covered by the AppKit E2E step; the
        // latency gate can therefore exercise the real native-tab, first-frame and
        // asynchronous PTY path without Accessibility or stealing keyboard focus.
        name: "tab-latency",
        what: "background release new-tab request-to-first-frame and PTY-attach latency",
        needs: &[Cap::Gpu, Cap::Shell],
        cmd: "sh scripts/check-tab-open-latency.sh",
    },
    Step {
        // **Its own step, and `--test-threads=1` is why.** These tests read process-wide
        // resident memory; run beside their siblings in `model` they measure the other
        // tests' allocations, which is METHOD §7's +4 MB → +651 MB. `model` cannot carry
        // the flag without serialising 690 tests that do not need it.
        //
        // Defaults are deliberately small (`MT_STRESS_MB=2`, `MT_SOAK_SECONDS=3`) so the
        // gate keeps running it. The long pass is `cargo xtask stress --combined`.
        name: "stress",
        what: "W9.1/W9.2: the combined stress matrix, and RSS slope over a sustained run",
        needs: &[Cap::Shell],
        cmd: "cargo test -p mt-core --test stress --test latency --no-fail-fast \
              -- --test-threads=1 --nocapture",
    },
    Step {
        // **Its own step rather than a passenger in `stress`, and CI is the reason.** The
        // budget needs `--test-threads=1` — measured beside `model`'s 690 parallel tests it
        // reads their contention as the shell's latency, METHOD §9 exactly — and `stress`
        // is the only other serial step. But `stress` is in neither CI job: putting the
        // budget there would have skipped it in `model` and run it nowhere, which is a gate
        // that cannot fire. Folding `stress` into CI instead would have dragged the RSS soak
        // onto a hosted runner, where nobody has measured whether its reading survives.
        //
        // Cheap enough to keep in the required job: about a third of a second, most of it
        // the `sleep 0.15` control that proves the budget can go red at all.
        name: "cmd-latency",
        what: "a group of ordinary commands finishes inside its budget, through a real bare zsh",
        needs: &[Cap::Shell],
        cmd: "cargo test -p mt-core --test command_latency --no-fail-fast \
              -- --test-threads=1 --nocapture",
    },
    Step {
        name: "parser-performance",
        what: "release parser/model throughput and allocation budget on the fixed 25k-line corpus",
        needs: &[],
        cmd: "sh scripts/check-parser-performance.sh",
    },
    Step {
        name: "app",
        what: "mt-app and xtask",
        needs: &[],
        cmd: "cargo test -p mt-app -p xtask --no-fail-fast -- --nocapture",
    },
    Step {
        // Excluded from the workspace and carrying its own `Cargo.lock`, so it needs its own
        // invocation — `cargo test --workspace` does not reach it. The empty `[workspace]`
        // table in its manifest is what keeps it out from inside a git worktree; do not
        // remove it. Its tallies print only under `--nocapture`.
        // R1e / `R2x-07`: the third lineage runs **here**, inside the existing step, rather
        // than in a step of its own. A separate `oracle-ghostty` step would be invisible to
        // every caller that already names `oracle` — CI's `headless` job and the standing
        // `cargo xtask gate seam model app oracle` — and re-creating that invisibility is
        // exactly the failure the row records. The wrapper adds `--features ghostty` when the
        // pinned toolchain is present and prints one classified `; skipping` line when it is
        // not, so a machine without Zig 0.15.2 is *counted*, not quiet. It echoes the cargo
        // command it runs, which keeps this step's "paste it and reproduce the verdict"
        // property that a bare script path would otherwise cost.
        name: "oracle",
        what: "differential oracle against rio-vt, wezterm-term and (with the toolchain) libghostty",
        needs: &[],
        cmd: "sh crates/mt-oracle/tools/ghostty-toolchain.sh --run-oracle",
    },
];

#[derive(Default)]
struct Counts {
    ran: u32,
    failed: u32,
    ignored: u32,
    filtered: u32,
    /// `harness = false` binaries report themselves; these are their numbers.
    bespoke_passed: u32,
    bespoke_failed: u32,
    bespoke_skipped: u32,
}

struct Outcome {
    name: &'static str,
    code: i32,
    counts: Counts,
    /// (capability, reason text, how many times) — reasons kept verbatim.
    skips: Vec<(Cap, String, u32)>,
    log: PathBuf,
}

/// A declared gap. `step: None` covers every step; `Some(name)` covers one.
///
/// Per-step exists because a bare capability is broader than it looks: `other-shell` is
/// one skip in `model` (`no fish`, mt-core/src/pty.rs:1931) but **five** possible ones in
/// `render` (`not zsh`, mt-gpu/src/renderer.rs:8708, 9355, 9508, 9552, 9615). Waiving the
/// capability outright would let `render` start skipping five tests under a waiver written
/// for a different step, in a step measured at zero — silent absorption, which is the one
/// thing this file exists to prevent.
struct Waiver {
    step: Option<String>,
    cap: Cap,
}

fn is_waived(waivers: &[Waiver], step: &str, cap: Cap) -> bool {
    waivers
        .iter()
        .any(|w| w.cap == cap && w.step.as_deref().is_none_or(|s| s == step))
}

impl Outcome {
    fn total_skips(&self) -> u32 {
        self.skips.iter().map(|(_, _, n)| n).sum()
    }
    fn unwaived(&self, waivers: &[Waiver]) -> u32 {
        self.skips
            .iter()
            .filter(|(c, _, _)| !is_waived(waivers, self.name, *c))
            .map(|(_, _, n)| n)
            .sum()
    }
}

/// Pulls every `…; skipping` out of one line.
///
/// Occurrence-wise, not line-wise: with tests running in parallel under `--nocapture` two
/// messages land on one line often enough to matter — measured, `"…autoscroll… okno Metal
/// device or no shell; skipping"` — and a line count would have read that as one skip.
fn skips_in(line: &str, out: &mut Vec<(Cap, String)>) {
    const MARK: &str = "; skipping";
    let mut cut = 0usize;
    while let Some(rel) = line[cut..].find(MARK) {
        let end = cut + rel;
        // The reason runs back to whatever ended the previous message on this line.
        let reason = line[cut..end].trim();
        // A libtest status line can be glued to the front — `test foo ... ` on its own when
        // the skip lands before the verdict, or `test foo ... ok` when another thread's
        // verdict lands first. Both end at the last `... `, and the stray `ok` comes off
        // after it. Without this the same reason groups under several names.
        let reason = match reason.rsplit_once("... ") {
            Some((_, tail)) => tail.strip_prefix("ok").unwrap_or(tail),
            None => reason,
        }
        .trim();
        if !reason.is_empty() {
            out.push((classify(reason), reason.to_string()));
        }
        cut = end + MARK.len();
    }
}

/// `test result: ok. 726 passed; 0 failed; 8 ignored; 0 measured; 0 filtered out; …`
fn tally(line: &str, c: &mut Counts) {
    let Some(rest) = line.strip_prefix("test result:") else {
        return;
    };
    // `ok.` / `FAILED.` is glued to the front of the first field, so it comes off before
    // the fields are read rather than inside the loop.
    let rest = rest
        .trim_start()
        .trim_start_matches("ok.")
        .trim_start_matches("FAILED.");
    for field in rest.split(';') {
        let mut it = field.split_whitespace();
        let Some(Ok(n)) = it.next().map(str::parse::<u32>) else {
            continue;
        };
        match it.next() {
            Some("passed") => c.ran += n,
            Some("failed") => c.failed += n,
            Some("ignored") => c.ignored += n,
            Some("filtered") => c.filtered += n,
            _ => {}
        }
    }
}

/// `47 passed, 0 failed, 15 skipped` — what `harness = false` binaries print for themselves.
/// Their skips are decisions inside the test program (a chord that would hide the
/// developer's app), not a capability the host is missing, so they are reported apart.
fn tally_bespoke(line: &str, c: &mut Counts) {
    let f: Vec<&str> = line.split(", ").collect();
    if f.len() != 3 || !f[0].ends_with(" passed") || !f[2].ends_with(" skipped") {
        return;
    }
    let num = |s: &str| {
        s.split_whitespace()
            .next()
            .and_then(|n| n.parse::<u32>().ok())
    };
    if let (Some(p), Some(fl), Some(s)) = (num(f[0]), num(f[1]), num(f[2])) {
        c.bespoke_passed += p;
        c.bespoke_failed += fl;
        c.bespoke_skipped += s;
    }
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::workspace_root().join("target"))
}

/// Runs one step, echoing cargo's own output through untouched while counting it.
///
/// Nothing is summarised away: the raw stream is what a claim of "the suite is green" has
/// to be read off, and a run that reported "1527 passed, exit 0" over a reliably failing
/// test is why that is written down here.
fn run(step: &Step) -> Result<Outcome, String> {
    let root = crate::workspace_root();
    let logs = target_dir().join("gate");
    std::fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    let log = logs.join(format!("{}.log", step.name));

    println!("\n\x1b[1m── {} ──\x1b[0m {}", step.name, step.what);
    println!("$ {}", step.cmd);

    let mut child = Command::new("/bin/sh")
        .arg("-c")
        // One pipe, so cargo's stderr and libtest's stdout keep their order.
        .arg(format!("{} 2>&1", step.cmd))
        .current_dir(&root)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("could not start `{}`: {e}", step.cmd))?;

    let mut counts = Counts::default();
    let mut found: Vec<(Cap, String)> = Vec::new();
    let mut file = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let stdout = child.stdout.take().expect("piped");
    for line in BufReader::new(stdout).lines() {
        let line = line.map_err(|e| format!("reading output: {e}"))?;
        let _ = writeln!(file, "{line}");
        println!("{line}");
        tally(&line, &mut counts);
        tally_bespoke(&line, &mut counts);
        skips_in(&line, &mut found);
    }
    let code = child
        .wait()
        .map_err(|e| format!("waiting on `{}`: {e}", step.cmd))?
        .code()
        .unwrap_or(-1);

    let mut skips: Vec<(Cap, String, u32)> = Vec::new();
    for (cap, reason) in found {
        match skips.iter_mut().find(|(_, r, _)| *r == reason) {
            Some(e) => e.2 += 1,
            None => skips.push((cap, reason, 1)),
        }
    }
    skips.sort_by_key(|entry| std::cmp::Reverse(entry.2));
    Ok(Outcome {
        name: step.name,
        code,
        counts,
        skips,
        log,
    })
}

/// `Ok(false)` — a clean run, exit 0. `Ok(true)` — PARTIAL, exit 2 (§ `main.rs`). `Err` —
/// FAILED or INCOMPLETE, exit 1. Three verdicts need three exit codes: GAT-04 measured a
/// PARTIAL run exiting 0, the same `$?` as green, which is why the caller cannot fold this
/// back into a plain `Result<(), String>`.
pub fn gate(args: &[String]) -> Result<bool, String> {
    let mut waived: Vec<Waiver> = Vec::new();
    let mut wanted: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--list" => {
                for s in STEPS {
                    println!("{:<14} {:<12} {}", s.name, caps(s.needs), s.what);
                    println!("{:>14} $ {}", "", s.cmd);
                }
                return Ok(false);
            }
            "--waive" => {
                let v = it.next().ok_or("--waive wants a comma-separated list")?;
                for entry in v.split(',').filter(|s| !s.is_empty()) {
                    // `cap` waives everywhere; `step:cap` waives in one step only.
                    let (step, name) = match entry.split_once(':') {
                        Some((s, c)) => {
                            if !STEPS.iter().any(|st| st.name == s) {
                                return Err(format!("unknown step `{s}` in --waive; try --list"));
                            }
                            (Some(s.to_string()), c)
                        }
                        None => (None, entry),
                    };
                    let cap = Cap::parse(name).ok_or_else(|| {
                        format!("unknown capability `{name}`; known: gpu, shell, other-shell, fonts, tool, unclassified")
                    })?;
                    waived.push(Waiver { step, cap });
                }
            }
            other if other.starts_with('-') => return Err(format!("unknown flag `{other}`")),
            name => {
                if !STEPS.iter().any(|s| s.name == name) {
                    return Err(format!("unknown step `{name}`; try --list"));
                }
                wanted.push(name);
            }
        }
    }

    let selected: Vec<&Step> = STEPS
        .iter()
        .filter(|s| wanted.is_empty() || wanted.contains(&s.name))
        .collect();
    // `R9d-01`: a step nobody asked for and a step with nothing to run print the same
    // absence, which is METHOD §6's `0 vs 0` one level up — at step selection rather than
    // inside a step. `cargo xtask gate seam model app oracle` was the standing command in
    // sixteen session blocks and it never touched `mt-gpu`; the verdict said
    // `PARTIAL — everything that ran, passed` and named nothing, because the four missing
    // steps were never selected rather than skipped. So the unselected steps are carried
    // into the report by name.
    let unselected = unselected_steps(&wanted);

    if !waived.is_empty() {
        let list: Vec<String> = waived
            .iter()
            .map(|w| match &w.step {
                Some(s) => format!("{s}:{}", w.cap.name()),
                None => format!("{} (every step)", w.cap.name()),
            })
            .collect();
        println!("gate: waiving {}", list.join(", "));
        println!(
            "      a waived run cannot report PASSED; the verdict is PARTIAL and names what did not run."
        );
    }

    let mut outcomes = Vec::new();
    for step in &selected {
        outcomes.push(run(step)?);
    }
    report(&outcomes, &waived, &unselected)
}

/// The steps `wanted` leaves out. An empty `wanted` selects everything, so it leaves out
/// nothing — the two are not the same list and reading one off the other is the mistake
/// `R9d-01` records.
fn unselected_steps(wanted: &[&str]) -> Vec<&'static str> {
    STEPS
        .iter()
        .filter(|s| !(wanted.is_empty() || wanted.contains(&s.name)))
        .map(|s| s.name)
        .collect()
}

fn caps(caps: &[Cap]) -> String {
    if caps.is_empty() {
        return "—".into();
    }
    caps.iter().map(|c| c.name()).collect::<Vec<_>>().join(",")
}

/// `unselected` is the steps the caller did not name — empty for a bare `cargo xtask gate`.
/// It is reported separately from skips on purpose: a skip is a capability the machine did
/// not have, an unselected step is coverage the *caller* declined, and folding the two
/// together is how `PARTIAL — everything that ran, passed` came to describe four steps out
/// of eight (`R9d-01`).
fn report(
    outcomes: &[Outcome],
    waived: &[Waiver],
    unselected: &[&'static str],
) -> Result<bool, String> {
    let (summary, any_failed, any_unwaived, any_waived) = compose(outcomes, waived, unselected);

    print!("{summary}");
    let _ = std::io::stdout().flush();

    // GitHub renders this under the job. A run whose console nobody opens still shows what
    // did not execute.
    if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        let plain: String = strip_ansi(&summary);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
        {
            let _ = writeln!(f, "```\n{plain}\n```");
        }
    }

    if any_failed {
        Err("one or more steps failed".into())
    } else if any_unwaived {
        Err("tests were skipped that nothing waived — see the list above".into())
    } else {
        // `any_waived` is set exactly when some step's own verdict was PARTIAL — the two
        // branches above already claimed FAILED and INCOMPLETE, so what remains is
        // either PARTIAL (a waived skip is present) or a clean pass.
        Ok(any_waived)
    }
}

/// The report as text, with no IO — so a test can read what a run would have printed.
/// Returns `(summary, any_failed, any_unwaived, any_waived)` — the three flags the caller
/// turns into exit 1 / exit 2 / exit 0.
///
/// **A subset run deliberately does not move the exit code.** `unselected` changes what the
/// report *says*, not what it returns: CI's `headless` job names four steps and treats 0 and
/// 2 as green, and re-defining 2 to mean "you named a subset" would make that job's exit
/// code stop meaning "a capability was waived". Naming the gap is R9d-01's ask; re-coding it
/// is the editorial question the row explicitly leaves to the operator.
fn compose(
    outcomes: &[Outcome],
    waived: &[Waiver],
    unselected: &[&'static str],
) -> (String, bool, bool, bool) {
    let mut summary = String::new();
    let _ = writeln!(summary, "\n\x1b[1m════ gate ════\x1b[0m\n");
    let _ = writeln!(
        summary,
        "{:<14} {:>6} {:>7} {:>8} {:>6}  verdict",
        "step", "ran", "failed", "skipped", "exit"
    );

    let (mut any_failed, mut any_unwaived, mut any_waived) = (false, false, false);
    for o in outcomes {
        let unwaived = o.unwaived(waived);
        let skipped = o.total_skips();
        let verdict = if o.code != 0 || o.counts.failed > 0 || o.counts.bespoke_failed > 0 {
            any_failed = true;
            "\x1b[31mFAILED\x1b[0m"
        } else if unwaived > 0 {
            any_unwaived = true;
            "\x1b[31mINCOMPLETE\x1b[0m"
        } else if skipped > 0 {
            any_waived = true;
            "\x1b[33mPARTIAL\x1b[0m"
        } else {
            "\x1b[32mpassed\x1b[0m"
        };
        let _ = writeln!(
            summary,
            "{:<14} {:>6} {:>7} {:>8} {:>6}  {}",
            o.name,
            o.counts.ran + o.counts.bespoke_passed,
            o.counts.failed + o.counts.bespoke_failed,
            skipped,
            o.code,
            verdict
        );
    }

    for o in outcomes {
        if o.skips.is_empty() && o.counts.bespoke_skipped == 0 && o.counts.ignored == 0 {
            continue;
        }
        let _ = writeln!(summary, "\n  {} — what did not run:", o.name);
        for (cap, reason, n) in &o.skips {
            let mark = if is_waived(waived, o.name, *cap) {
                "waived "
            } else {
                "NOT RUN"
            };
            let _ = writeln!(summary, "    {mark} {:>4}×  [{}] {reason}", n, cap.name());
        }
        if o.counts.bespoke_skipped > 0 {
            let _ = writeln!(
                summary,
                "    by-design {:>2}×  scenarios the test program declines on purpose (pasteboard, hiding the app)",
                o.counts.bespoke_skipped
            );
        }
        if o.counts.ignored > 0 {
            let _ = writeln!(
                summary,
                "    #[ignore] {:>2}×  diagnostic probes and release-only measurements; \
                 run them with `-- --ignored --nocapture`, the measurements under `--release`",
                o.counts.ignored
            );
        }
        let _ = writeln!(summary, "    raw output: {}", o.log.display());
    }

    // Printed before the verdict, and unconditionally when a subset ran — including over a
    // clean `passed`, which is the case that reads most like full coverage and is not.
    if !unselected.is_empty() {
        let _ = writeln!(
            summary,
            "\n  \x1b[33mNOT SELECTED\x1b[0m — {} of {} steps were not asked for, so nothing above \
             describes them:\n    {}\n    Run `cargo xtask gate` with no step names to run all {}.",
            unselected.len(),
            STEPS.len(),
            unselected.join(", "),
            STEPS.len()
        );
    }

    let scope = format!("{} of {} steps", outcomes.len(), STEPS.len());
    let verdict = if any_failed {
        format!("\x1b[31mgate: FAILED\x1b[0m ({scope})")
    } else if any_unwaived {
        format!(
            "\x1b[31mgate: INCOMPLETE — tests did not run, and nothing declared that they would not\x1b[0m ({scope})"
        )
    } else if any_waived {
        format!(
            "\x1b[33mgate: PARTIAL — everything that ran, passed; the lines above did not run\x1b[0m ({scope})"
        )
    } else if unselected.is_empty() {
        "\x1b[32mgate: passed — nothing skipped, every step selected\x1b[0m".to_string()
    } else {
        // Not `passed`: a subset that skipped nothing still covered less than the gate.
        format!(
            "\x1b[33mgate: passed for what was selected — nothing skipped, but only {scope} ran\x1b[0m"
        )
    };
    let _ = writeln!(summary, "\n{verdict}");

    (summary, any_failed, any_unwaived, any_waived)
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The positive control for the skip meter. A counter that reports zero on a machine
    /// where everything happens to work proves nothing about a machine where it does not,
    /// so the parser is shown a line it must see — including the interleaved form that a
    /// line count gets wrong, taken verbatim from a real `--nocapture` run.
    #[test]
    fn the_skip_meter_sees_a_skip_and_counts_occurrences_not_lines() {
        let mut out = Vec::new();
        skips_in("no Metal device; skipping", &mut out);
        assert_eq!(out.len(), 1, "the meter missed a plain skip");
        assert_eq!(out[0].0, Cap::Gpu);

        // Measured interleaving: two tests writing at once put a status and a message on
        // one line. `grep -c` reads this as one skip; there are two.
        out.clear();
        skips_in(
            "test renderer::selection_tests::autoscroll ... okno Metal device or no shell; skipping",
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].1, "no Metal device or no shell",
            "status text leaked into the reason"
        );

        // The other shape, also measured: the skip lands before any verdict, so the status
        // has no `ok` on it. Both must group under one reason or the table double-counts.
        out.clear();
        skips_in(
            "test context::tests::a_different_backing_scale ... no Metal device; skipping",
            &mut out,
        );
        assert_eq!(
            out[0].1, "no Metal device",
            "status text leaked into the reason"
        );

        out.clear();
        skips_in("no shell; skippingno fish; skipping", &mut out);
        assert_eq!(out.len(), 2, "two messages on one line must count as two");
        assert_eq!(out[0].0, Cap::Shell);
        assert_eq!(out[1].0, Cap::OtherShell);
        for message in [
            "no nushell; skipping",
            "no nu; skipping",
            "nushell 0.109 predates native click_events; skipping",
        ] {
            out.clear();
            skips_in(message, &mut out);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].0, Cap::OtherShell, "{message}");
        }
    }

    /// A line with no skip in it must not produce one — the other half of the control.
    #[test]
    fn the_skip_meter_stays_quiet_on_ordinary_output() {
        let mut out = Vec::new();
        skips_in("test result: ok. 726 passed; 0 failed; 8 ignored", &mut out);
        skips_in("mt-gpu: grid font JetBrains Mono 14pt @ 2x", &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    /// `"no Metal device or no shell"` names two capabilities. Charging it to `shell` would
    /// let `--waive shell` absorb a machine with no GPU, which is the quiet green this
    /// whole file exists to prevent.
    #[test]
    fn a_skip_naming_two_capabilities_is_charged_to_the_harder_one() {
        assert_eq!(classify("no Metal device or no shell"), Cap::Gpu);
    }

    /// **The wording is a contract between two files.** `ghostty-toolchain.sh` prints this
    /// exact sentence when Zig 0.15.2 is absent, and the whole value of `R2x-07`'s fix is
    /// that the absence is *counted* rather than silent. If the script's wording drifts,
    /// `classify` charges it to `Unclassified`, and an `Unclassified` skip is never
    /// tolerated — so this asserts the literal string rather than a hand-written paraphrase.
    #[test]
    fn an_absent_zig_toolchain_is_charged_to_zig_and_not_swallowed() {
        let msg = "no zig 0.15.2 toolchain for libghostty (run crates/mt-oracle/tools/ghostty-toolchain.sh --provision)";
        assert_eq!(classify(msg), Cap::Zig);
        assert_eq!(
            Cap::parse("zig"),
            Some(Cap::Zig),
            "`--waive oracle:zig` must be spellable"
        );

        // And it must not be absorbed by a waiver written for something else — `tool` was
        // the tempting home for it and would have let `--waive tool` (git) hide it too.
        let tool = [Waiver {
            step: None,
            cap: Cap::Tool,
        }];
        assert!(
            !is_waived(&tool, "oracle", Cap::Zig),
            "a `tool` waiver swallowed the toolchain skip"
        );
    }

    /// `--waive model:other-shell` must not cover `render`. `no fish` is one skip in
    /// mt-core; `not zsh` is five sites in mt-gpu's renderer, in a step measured at zero.
    /// A bare capability waiver would absorb all five the day one of them starts firing.
    #[test]
    fn a_waiver_named_for_one_step_does_not_cover_another() {
        let scoped = [Waiver {
            step: Some("model".into()),
            cap: Cap::OtherShell,
        }];
        assert!(is_waived(&scoped, "model", Cap::OtherShell));
        assert!(
            !is_waived(&scoped, "render", Cap::OtherShell),
            "the waiver leaked into render"
        );
        assert!(
            !is_waived(&scoped, "model", Cap::Gpu),
            "the waiver leaked to another capability"
        );

        let global = [Waiver {
            step: None,
            cap: Cap::OtherShell,
        }];
        assert!(
            is_waived(&global, "render", Cap::OtherShell),
            "a bare waiver must still cover every step"
        );
    }

    #[test]
    fn the_tally_reads_cargos_own_summary_line() {
        let mut c = Counts::default();
        tally(
            "test result: ok. 726 passed; 0 failed; 8 ignored; 0 measured; 3 filtered out; finished in 2.13s",
            &mut c,
        );
        assert_eq!((c.ran, c.failed, c.ignored), (726, 0, 8));
        tally(
            "test result: FAILED. 489 passed; 18 failed; 0 ignored; 0 measured; 0 filtered out;",
            &mut c,
        );
        assert_eq!((c.ran, c.failed), (1215, 18));
    }

    /// The `harness = false` binaries do not print `test result:` at all — their numbers
    /// come from a line of their own, and missing it would report `appkit` as 0 tests run.
    #[test]
    fn the_tally_reads_a_bespoke_harnesss_own_summary() {
        let mut c = Counts::default();
        tally_bespoke("47 passed, 0 failed, 15 skipped", &mut c);
        assert_eq!(
            (c.bespoke_passed, c.bespoke_failed, c.bespoke_skipped),
            (47, 0, 15)
        );
        tally_bespoke("something, else, entirely", &mut c);
        assert_eq!(
            c.bespoke_passed, 47,
            "a line that is not a summary must not tally"
        );
    }

    fn outcome(
        name: &'static str,
        code: i32,
        failed: u32,
        skips: Vec<(Cap, &str, u32)>,
    ) -> Outcome {
        Outcome {
            name,
            code,
            counts: Counts {
                ran: 1,
                failed,
                ..Default::default()
            },
            skips: skips
                .into_iter()
                .map(|(c, r, n)| (c, r.to_string(), n))
                .collect(),
            log: PathBuf::new(),
        }
    }

    /// R1-19 / GAT-04: a PARTIAL run and a clean run must not collapse onto the same
    /// caller-visible value. Before this, `report`'s `Ok(())` erased the distinction and
    /// `main.rs` mapped both to exit 0 — the same `$?` as a run with no skips at all.
    #[test]
    fn a_waived_skip_reports_true_a_clean_run_reports_false() {
        let clean = outcome("seam", 0, 0, vec![]);
        assert_eq!(
            report(&[clean], &[], &[]),
            Ok(false),
            "nothing skipped must report false (exit 0)"
        );

        let skipped = outcome("model", 0, 0, vec![(Cap::OtherShell, "no fish", 1)]);
        let waiver = [Waiver {
            step: None,
            cap: Cap::OtherShell,
        }];
        assert_eq!(
            report(&[skipped], &waiver, &[]),
            Ok(true),
            "a waived skip must report true (exit 2) — distinct from both false and Err"
        );
    }

    /// `R9d-01`. The standing command in sixteen session blocks was
    /// `cargo xtask gate seam model app oracle` — four of fourteen steps, `mt-gpu`'s among the
    /// four it never named — and the verdict printed
    /// `PARTIAL — everything that ran, passed` over it without naming one missing step.
    /// A step that was not asked for and a step with nothing to run printed the same
    /// absence, which is METHOD §6's `0 vs 0` at the level of step selection.
    ///
    /// Two halves, because a reader stuck at "yes" passes as quietly as one stuck at "no":
    /// the names must appear when a subset ran, and must **not** appear when every step did.
    #[test]
    fn a_subset_run_names_the_steps_it_did_not_select() {
        // The historical command, verbatim. These are what it left out, and `render`
        // — `cargo test -p mt-gpu`, gate.rs's own step for golden pixels and the FeedProbe
        // family — is the one that mattered.
        assert_eq!(
            unselected_steps(&["seam", "model", "app", "oracle"]),
            vec![
                "render",
                "shell-unit",
                "crash-report",
                "appkit",
                "frame-pacing",
                "input-latency",
                "tab-latency",
                "stress",
                "cmd-latency",
                "parser-performance"
            ],
            "the selection arithmetic no longer reports what a named subset leaves out"
        );
        assert!(
            unselected_steps(&[]).is_empty(),
            "a bare `cargo xtask gate` selects every step, so it leaves none out"
        );

        let clean = outcome("seam", 0, 0, vec![]);

        let (text, _, _, _) = compose(&[clean], &[], &["render", "appkit"]);
        let plain = strip_ansi(&text);
        assert!(
            plain.contains("NOT SELECTED"),
            "the report did not say a subset ran:\n{plain}"
        );
        assert!(
            plain.contains("render, appkit"),
            "the unselected steps were not named — a `PARTIAL` over one step reads as \
             coverage of eight:\n{plain}"
        );
        assert!(
            plain.contains(&format!("of {} steps", STEPS.len())),
            "the verdict did not say how much of the gate ran:\n{plain}"
        );
        assert!(
            !plain.contains("gate: passed — nothing skipped, every step selected"),
            "a subset with no skips claimed the full gate's verdict:\n{plain}"
        );

        // The other direction. Without this the assertions above are satisfied by a report
        // that prints the block unconditionally, which would say `0 of 8 not selected` on a
        // full run and teach the reader to ignore the line.
        let full: Vec<Outcome> = STEPS
            .iter()
            .map(|s| outcome(s.name, 0, 0, vec![]))
            .collect();
        let (text, _, _, _) = compose(&full, &[], &[]);
        let plain = strip_ansi(&text);
        assert!(
            !plain.contains("NOT SELECTED"),
            "a full run claimed steps were missing:\n{plain}"
        );
        assert!(
            plain.contains("gate: passed — nothing skipped, every step selected"),
            "a full clean run must still be able to say so:\n{plain}"
        );
    }

    /// The other two verdicts stay errors — only PARTIAL needed a new code. An unwaived
    /// skip is INCOMPLETE; a failing step is FAILED. Neither may collapse into `Ok(true)`.
    #[test]
    fn an_unwaived_skip_or_a_failed_step_still_errs() {
        let unwaived = outcome("model", 0, 0, vec![(Cap::Gpu, "no Metal device", 1)]);
        assert!(
            report(&[unwaived], &[], &[]).is_err(),
            "an undeclared skip must fail the gate"
        );

        let failed = outcome("model", 0, 1, vec![]);
        assert!(
            report(&[failed], &[], &[]).is_err(),
            "a failing step must fail the gate"
        );
    }
}
