//! `cargo xtask test` — the whole suite, in the wall-clock time of its longest binary.
//!
//! `cargo test --workspace` runs thirty-three test binaries one after another. Most of
//! them are CPU-bound and short; three are not. The AppKit suites (`harness = false`,
//! one `NSApplication` on the main thread, a run loop pumped between assertions) are
//! bound by display-link ticks and PTY round trips, and `e2e` alone is a minute of mostly
//! waiting. Run in series they *add*; run beside the rest they *overlap*, and the suite
//! finishes when `e2e` does.
//!
//! This is the measured reason it is not `cargo nextest`: nextest runs every test in its
//! own process, and `mt-gpu` (600 tests) and `mt-atlas` (130) each pay a per-process
//! cost — a Metal device, a shader library, a CoreText cascade — that in one process is
//! paid once. Under nextest those two crates cost 670 s and 280 s of CPU against 7 s and
//! 4 s in-process, and the run came out CPU-bound at the same wall clock as the serial
//! one. The unit of parallelism that pays here is the *binary*, with libtest's threads
//! inside it, which is what this does.
//!
//! It is a developer command, not the gate. `cargo xtask gate` streams every line,
//! tallies it and runs its timing-sensitive steps alone by design; this prints one line
//! per job and the tail of a failing log, and its jobs are chosen so none of them is a
//! timing budget. (`stress` and `command_latency` are in the workspace job here, as they
//! are under a bare `cargo test`, where they have never been the gate's evidence.)
//!
//! One build first, so the jobs only ever *run*: cargo releases the build-directory lock
//! once compilation is done, and four `cargo test` invocations over a fresh target ran
//! concurrently without a single `Blocking waiting for file lock` when measured.
//! Each job also receives its own empty `XDG_CONFIG_HOME`; tests exercise checked-in defaults,
//! not the developer's live font/theme settings, and separate jobs cannot write into one
//! another's configuration while they overlap.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

struct Job {
    name: &'static str,
    cmd: &'static str,
}

/// Longest first, so it is the first thing scheduled and the run ends when it does.
const JOBS: [Job; 4] = [
    Job {
        name: "appkit-e2e",
        cmd: "cargo test -p mt-shell --test e2e",
    },
    Job {
        name: "appkit-panes",
        cmd: "cargo test -p mt-shell --test pane_lifecycle --test tab_title --test tab_visuals --test close_confirmation --test window_restoration --test retirement_lifecycle --test pending_tab_lifecycle --test native_drag_end --test tab_regressions --test tab_switch_presentation --test overlay_ime",
    },
    Job {
        name: "workspace",
        cmd: "cargo test --workspace --exclude mt-shell",
    },
    Job {
        name: "shell",
        cmd: "cargo test -p mt-shell --lib && cargo test -p mt-shell --doc",
    },
];

pub fn test() -> Result<(), String> {
    let root = crate::workspace_root();
    let logs = root.join("target").join("xtask-test");
    std::fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    let config_root = logs.join(format!("config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&config_root);
    std::fs::create_dir_all(&config_root).map_err(|e| format!("{}: {e}", config_root.display()))?;

    let started = Instant::now();
    println!("\x1b[1m── build ──\x1b[0m");
    let built = Command::new("cargo")
        .args(["test", "--workspace", "--no-run"])
        .current_dir(&root)
        .status()
        .map_err(|e| format!("could not start cargo: {e}"))?;
    if !built.success() {
        return Err("the test build failed".into());
    }
    let build_secs = started.elapsed().as_secs_f64();

    let mut running = Vec::new();
    for job in &JOBS {
        let log = logs.join(format!("{}.log", job.name));
        let config = config_root.join(job.name);
        std::fs::create_dir_all(&config).map_err(|e| format!("{}: {e}", config.display()))?;
        let file = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let child = Command::new("/bin/sh")
            .arg("-c")
            // One pipe, so cargo's stderr and libtest's stdout keep their order in the log.
            .arg(format!("{} 2>&1", job.cmd))
            .current_dir(&root)
            .env("XDG_CONFIG_HOME", &config)
            .stdout(Stdio::from(file))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start `{}`: {e}", job.cmd))?;
        println!("\x1b[1m── {} ──\x1b[0m $ {}", job.name, job.cmd);
        running.push((job, log, child, Instant::now()));
    }

    // Polled rather than waited on in order, so each job's time is its own and a job
    // that finishes early is reported when it finishes.
    let mut failed: Vec<(&str, PathBuf)> = Vec::new();
    let mut pending = running;
    while !pending.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let mut done = None;
        for (i, (job, _, child, _)) in pending.iter_mut().enumerate() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    done = Some((i, status));
                    break;
                }
                Ok(None) => {}
                Err(e) => return Err(format!("waiting on `{}`: {e}", job.cmd)),
            }
        }
        let Some((i, status)) = done else {
            continue;
        };
        let (job, log, _, at) = pending.remove(i);
        let secs = at.elapsed().as_secs_f64();
        let tag = if status.success() {
            "\x1b[32mok\x1b[0m  "
        } else {
            "\x1b[31mFAIL\x1b[0m"
        };
        println!("{tag} {:<13} {secs:6.1}s  {}", job.name, summarise(&log));
        if !status.success() {
            failed.push((job.name, log));
        }
    }

    println!(
        "\nbuild {build_secs:.0}s, tests {:.0}s, total {:.0}s; logs in {}",
        started.elapsed().as_secs_f64() - build_secs,
        started.elapsed().as_secs_f64(),
        logs.display()
    );
    let _ = std::fs::remove_dir_all(&config_root);
    if failed.is_empty() {
        return Ok(());
    }
    for (name, log) in &failed {
        println!(
            "\n\x1b[1m── {name}: last 40 lines of {} ──\x1b[0m",
            log.display()
        );
        if let Ok(text) = std::fs::read_to_string(log) {
            let lines: Vec<&str> = text.lines().collect();
            for line in &lines[lines.len().saturating_sub(40)..] {
                println!("{line}");
            }
        }
        let _ = std::io::stdout().flush();
    }
    Err(format!(
        "{} of {} jobs failed: {}",
        failed.len(),
        JOBS.len(),
        failed
            .iter()
            .map(|(n, _)| *n)
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// libtest's `test result:` lines summed, plus the AppKit suites' own `ok`/`FAIL` lines,
/// which never print a `test result` because they are not libtest.
fn summarise(log: &PathBuf) -> String {
    let Ok(text) = std::fs::read_to_string(log) else {
        return String::new();
    };
    let (mut passed, mut failed, mut scenarios_ok, mut scenarios_failed) = (0u32, 0u32, 0u32, 0u32);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("test result: ") {
            // `ok. 15 passed; 0 failed; 0 ignored; …` — the count precedes its word.
            let words: Vec<&str> = rest.split_whitespace().collect();
            for pair in words.windows(2) {
                let n = pair[0].parse::<u32>().unwrap_or(0);
                match pair[1] {
                    "passed;" => passed += n,
                    "failed;" => failed += n,
                    _ => {}
                }
            }
        } else if line.starts_with("ok   ") {
            scenarios_ok += 1;
        } else if line.starts_with("FAIL ") {
            scenarios_failed += 1;
        }
    }
    let mut out = Vec::new();
    if passed + failed > 0 {
        out.push(format!("{passed} passed, {failed} failed"));
    }
    if scenarios_ok + scenarios_failed > 0 {
        out.push(format!(
            "{scenarios_ok} scenarios ok, {scenarios_failed} failed"
        ));
    }
    out.join("; ")
}
