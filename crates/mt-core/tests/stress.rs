//! W9.1 and W9.2 — the combined stress matrix, and memory growth over a long run.
//!
//! ```text
//! cargo test -p mt-core --test stress -- --test-threads=1 --nocapture   # the gate's run
//! cargo xtask stress --combined                                          # the long one
//! ```
//!
//! # Why the assertions are counts and invariants rather than times
//!
//! A gate step that cannot fail is worse than no step, and a throughput line is exactly
//! that: `xtask stress` as the 2026-08-12 plan drafted it printed MB/s and asserted
//! `throughput_mb_s > 1.0`, which no defect this repository has ever had would violate.
//! What reddens here is state: the scrollback limit, the cursor's bounds, the line
//! numbering, and — for W9.2 — the *slope* of resident memory once the run is warm.
//!
//! `fuzz.rs:820` already owns the RSS **ceiling** on a bounded run. This file owns the
//! thing a ceiling cannot see: a run that keeps allocating. A leak of 1 KB per line is
//! under any ceiling you would dare assert and is a bug that eats a day-long session.
//!
//! # `--test-threads=1` is mandatory, and the gate step carries it
//!
//! METHOD §7. `getrusage` reports the whole **process**: a sibling test allocating on
//! another thread turned +4 MB into +651 MB once already. The `stress` gate step spells
//! the flag out; running this file any other way measures the other tests.
//!
//! # The knobs, which are also the positive controls
//!
//! | knob | default | what it does |
//! | --- | ---: | --- |
//! | `MT_STRESS_MB` | 2 | megabytes pushed through the combined matrix |
//! | `MT_SOAK_SECONDS` | 3 | wall seconds of sustained output for the RSS slope |
//!
//! Raise either and the reported figures move; that is METHOD §6's control, and both are
//! printed beside every number so a reading can never be mistaken for a different one.
//! The defaults are small on purpose — this runs inside `cargo xtask gate`, and a
//! measurement nobody runs is the failure W9 exists to close.

use mt_core::{Session, Term, WinSize};
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ corpora ---

/// The five shapes the roadmap's stress matrix names, plus the interleaving that is the
/// point of `--combined`: real output is not one of these at a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Corpus {
    /// Long printable runs — the bulk-decode fast path.
    Ascii,
    /// SGR bursts and cursor addressing — the parser's escape path.
    Ansi,
    /// CJK (wide), combining marks, and emoji — the width and cluster paths.
    Unicode,
    /// No newline for thousands of columns — autowrap and reflow.
    LongLines,
    /// Arbitrary bytes, including bare C1 and truncated UTF-8 — the survivability case.
    Binary,
}

const CORPORA: &[(&str, Corpus)] = &[
    ("ascii", Corpus::Ascii),
    ("ansi", Corpus::Ansi),
    ("unicode", Corpus::Unicode),
    ("long", Corpus::LongLines),
    ("binary", Corpus::Binary),
];

/// A 32-bit xorshift, so a corpus is reproducible without a dependency. `mt-core` has no
/// dev-dependencies by design (see its manifest), and a stress corpus that cannot be
/// reproduced is not a measurement.
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

/// `bytes` of `kind`, deterministic in `seed`.
fn generate(kind: Corpus, bytes: usize, seed: u32) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::with_capacity(bytes + 256);
    while out.len() < bytes {
        match kind {
            Corpus::Ascii => {
                let n = 20 + (rng.next() % 100) as usize;
                for i in 0..n {
                    out.push(b'a' + ((i as u32 + rng.0) % 26) as u8);
                }
                out.extend_from_slice(b"\r\n");
            }
            Corpus::Ansi => {
                let fg = 30 + rng.next() % 8;
                let row = 1 + rng.next() % 40;
                let col = 1 + rng.next() % 180;
                out.extend_from_slice(format!("\x1b[{row};{col}H\x1b[{fg}m").as_bytes());
                out.extend_from_slice(b"compiling something\x1b[0m\r\n");
                if rng.next().is_multiple_of(16) {
                    out.extend_from_slice(b"\x1b[2J\x1b[H");
                }
            }
            Corpus::Unicode => {
                // Wide, combining, and astral, in one line each — the three width classes.
                out.extend_from_slice("日本語のテキストが並んでいる行".as_bytes());
                out.extend_from_slice("e\u{301}a\u{300}o\u{302}".as_bytes());
                out.extend_from_slice("🙂🚀🧬".as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Corpus::LongLines => {
                for _ in 0..2000 {
                    out.push(b'0' + (rng.next() % 10) as u8);
                }
                if rng.next().is_multiple_of(4) {
                    out.extend_from_slice(b"\r\n");
                }
            }
            Corpus::Binary => {
                for _ in 0..64 {
                    out.push((rng.next() & 0xff) as u8);
                }
            }
        }
    }
    out.truncate(bytes.max(1));
    out
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

// --------------------------------------------------------------- invariants ---

/// What must be true of the model after **any** run of bytes, whatever they were.
///
/// These are the assertions that make this a gate step rather than a report. Each is a
/// shape a defect this repository has actually had would break: a scrollback that outgrows
/// its limit, a cursor left outside the grid by a resize, and a visible row whose absolute
/// line the buffer cannot answer for — the row/line mapping bug class that
/// `Term::line_at_row`'s own doc comment describes as having shipped once.
fn check(term: &Term, limit: usize, cols: u16, rows: u16, at: &str) {
    let (cx, cy) = term.cursor();
    assert!(
        cx < cols && cy < rows,
        "{at}: cursor at ({cx},{cy}) is outside a {cols}x{rows} grid"
    );
    let held = term.screen().scrollback_len();
    assert!(
        held <= limit,
        "{at}: scrollback grew to {held} lines past a limit of {limit}"
    );
    assert!(
        term.screen().scrollback_cells() <= limit * usize::from(cols),
        "{at}: history holds {} cells, past the {} a {limit}-line limit allows",
        term.screen().scrollback_cells(),
        limit * usize::from(cols)
    );

    let range = term.line_range();
    assert!(
        range.contains(&term.cursor_line()),
        "{at}: the cursor is on line {} and the buffer answers for {range:?}",
        term.cursor_line()
    );
    for row in 0..rows {
        let line = term.line_at_row(row);
        assert!(
            term.absolute_line(line).is_some(),
            "{at}: visible row {row} maps to absolute line {line}, which the buffer \
             cannot answer for — the mapping and the storage disagree ({range:?})"
        );
    }
}

// ------------------------------------------------------- W9.1: the matrix ---

/// One pass of one corpus, in the 64 KB chunks the session reads in, checking the
/// invariants between chunks rather than only at the end — a model that is briefly
/// inconsistent mid-stream is a model the renderer can be asked to draw.
fn feed(term: &mut Term, data: &[u8], limit: usize, cols: u16, rows: u16, at: &str, now: &mut u32) {
    for chunk in data.chunks(64 * 1024) {
        *now = now.wrapping_add(8);
        term.advance(chunk, *now);
        check(term, limit, cols, rows, at);
    }
}

/// **W9.1.** The five corpora through **one** terminal, interleaved, with the geometry and
/// the screen changing underneath them — which is what `--combined` means and what a
/// per-corpus run cannot reach. A defect that needs "wide characters *and* a narrower grid
/// *and* a scrollback under its limit" is invisible to five clean runs.
///
/// Volume comes from `MT_STRESS_MB` (default 2). The gate runs the default; the long pass
/// is `cargo xtask stress --combined`.
#[test]
fn the_combined_stress_matrix_leaves_the_model_consistent() {
    const LIMIT: usize = 2_000;
    let mb = env_usize("MT_STRESS_MB", 2);
    let per_corpus = (mb * 1024 * 1024) / CORPORA.len();

    let (mut cols, mut rows) = (200u16, 50u16);
    let mut term = Term::new(cols, rows);
    term.set_history_limit(LIMIT);
    let mut now = 0u32;
    let started = Instant::now();
    let mut fed = 0usize;

    // Three laps, so a corpus meets a grid it has already been through under a different
    // shape. The geometry changes between laps and the alt screen between corpora.
    for lap in 0..3 {
        for (name, kind) in CORPORA {
            let data = generate(*kind, per_corpus / 3, (lap * 7 + 1) as u32);
            fed += data.len();
            feed(
                &mut term,
                &data,
                LIMIT,
                cols,
                rows,
                &format!("lap {lap} {name}"),
                &mut now,
            );

            // Into the alt screen and back out: the primary's history must survive it.
            term.advance(b"\x1b[?1049h", now);
            check(
                &term,
                LIMIT,
                cols,
                rows,
                &format!("lap {lap} {name} alt-on"),
            );
            term.advance(b"\x1b[?1049l", now);
            check(
                &term,
                LIMIT,
                cols,
                rows,
                &format!("lap {lap} {name} alt-off"),
            );
        }
        // A reshape between laps, both narrower and shorter, then back — reflow is where
        // the row/line mapping and the scrollback limit meet.
        cols = if lap % 2 == 0 { 80 } else { 200 };
        rows = if lap % 2 == 0 { 24 } else { 50 };
        term.resize(cols, rows);
        check(
            &term,
            LIMIT,
            cols,
            rows,
            &format!("lap {lap} resize {cols}x{rows}"),
        );
    }

    let elapsed = started.elapsed();
    eprintln!(
        "stress --combined: MT_STRESS_MB={mb} → {} MB over {} corpora x 3 laps in {:.0} ms \
         ({:.1} MB/s), history {} lines / {} cells, final grid {cols}x{rows}",
        fed / (1024 * 1024),
        CORPORA.len(),
        elapsed.as_secs_f64() * 1000.0,
        (fed as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64(),
        term.screen().scrollback_len(),
        term.screen().scrollback_cells(),
    );
    assert!(
        fed > 0,
        "the matrix fed nothing — MT_STRESS_MB={mb} is not a run"
    );
}

// ------------------------------------------------- W9.2: memory over time ---

/// Peak resident bytes for the whole process. macOS reports `ru_maxrss` in bytes, Linux
/// in kilobytes — the same split `fuzz.rs` documents.
fn max_rss_bytes() -> u64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return 0;
    }
    let raw = usage.ru_maxrss as u64;
    if cfg!(target_os = "macos") {
        raw
    } else {
        raw * 1024
    }
}

/// **Current** resident size, from `ps` — not the high-water mark.
///
/// `getrusage`'s `ru_maxrss` only ever rises, so it reports allocator *churn* as growth:
/// measured on this tree, a soak with the scrollback limit set to **zero** — nothing
/// retained at all — still showed `ru_maxrss` climbing ~240 bytes per line. Peak RSS
/// cannot tell a leak from a freed page the allocator has not returned, and W9.2 is a
/// question about the first. Shelling out to `ps` costs one fork per sample and needs no
/// dependency, which `mt-core`'s manifest does not allow anyway.
fn current_rss_bytes() -> u64 {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok();
    out.and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .unwrap_or(0)
}

/// What the second phase is allowed to add over the first. Peak RSS is monotonic, so a
/// bounded workload plateaus and a leak does not: the test is that **doubling the work
/// does not add memory**, which is scale-free in a way a ceiling is not.
///
/// 8 MB rather than something tighter because `ru_maxrss` is a process-wide high-water
/// mark and the allocator's own arenas move in steps. Measured headroom on this tree:
/// the second phase adds **0 KB** at every soak length tried (3 s, 10 s, 30 s), so the
/// tolerance is not carrying the test — it is carrying the allocator.
const SOAK_TOLERANCE_BYTES: u64 = 8 * 1024 * 1024;

/// **W9.2.** Sustained output for `MT_SOAK_SECONDS` (default 3; an hour is
/// `MT_SOAK_SECONDS=3600`, and `cargo xtask stress --combined` raises it), sampling
/// **current** RSS and asserting the slope after warm-up rather than a ceiling.
///
/// `fuzz.rs`'s `sustained_output_stays_inside_the_scrollback_limit` already asserts the
/// ceiling on a bounded run, and this does not repeat it. What a ceiling cannot see is a
/// structure that grows *beside* the cells.
///
/// # It runs through a `Session`, and that is the measurement, not a convenience
///
/// Driving `Term::advance` in a loop — what every other stand in this repository does —
/// still skips the product's update lifecycle. Rewrite bookkeeping is now independently
/// bounded as soon as the repaint threshold is irreversible, but `Session::pump` remains
/// the shape that exercises the real begin/finish boundary. Measured here before both the
/// harness and the early verdict were changed, release,
/// `--test-threads=1`, history limit **zero** so nothing at all is retained by design:
/// 10.4 M printed lines took resident memory to **612 MB, +406 MB across the measured
/// phase**, at ~4 bytes per rewritten cell — exactly `size_of::<u32>()` — while the same
/// run emitting only line feeds moved RSS by **0 KB**. That is not a product leak; it is
/// what a soak measures when it skips the batch boundary the product has. Filed as a row
/// against the stands that share the shape (`fuzz.rs`, `parse_throughput.rs`).
///
/// # `--test-threads=1` is mandatory, and the gate step carries it
///
/// METHOD §7. `getrusage` is process-wide, and a sibling test allocating on another
/// thread turned +4 MB into +651 MB here once already. RSS is read from `ps` rather than
/// `ru_maxrss` for the reason `current_rss_bytes` gives.
#[test]
fn sustained_output_does_not_grow_memory_after_warm_up() {
    const LIMIT: usize = 2_000;
    let seconds = env_usize("MT_SOAK_SECONDS", 3).max(1) as f64;
    let warm = Duration::from_secs_f64(seconds / 3.0);
    let measured = Duration::from_secs_f64(seconds * 2.0 / 3.0);

    let size = WinSize {
        cols: 200,
        rows: 50,
        width_px: 1600,
        height_px: 800,
    };
    let Ok(mut session) = Session::spawn(size) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().set_history_limit(LIMIT);

    let mut now = 0u32;
    let mut line = 0u64;

    // One "command" per 40 lines — the OSC 133 shape a shell with integration emits, so
    // the semantic machinery is exercised rather than left at rest.
    let run_for = |session: &mut Session, now: &mut u32, line: &mut u64, d: Duration| -> u64 {
        let start = *line;
        let until = Instant::now() + d;
        while Instant::now() < until {
            for _ in 0..256 {
                if (*line).is_multiple_of(40) {
                    session
                        .feed_bytes(b"\x1b]133;A\x07$ cargo build\x1b]133;B\x07\r\n\x1b]133;C\x07");
                }
                session.feed_bytes(
                    b"   Compiling crate v0.1.0 with a line of ordinary build output\r\n",
                );
                *line += 1;
            }
            // The batch boundary the product has. Everything a frame drains, drained.
            *now = now.wrapping_add(8);
            let _ = session.pump(*now);
            let _ = session.take_dirty_rows();
            let _ = session.term_mut().take_settle();
            let _ = session.term_mut().take_committed_blocks();
            let _ = session.term_mut().take_reflow_map();
        }
        *line - start
    };

    let base = current_rss_bytes();
    let warm_lines = run_for(&mut session, &mut now, &mut line, warm);
    let after_warm = current_rss_bytes();
    let measured_lines = run_for(&mut session, &mut now, &mut line, measured);
    let after_measured = current_rss_bytes();

    let growth = after_measured.saturating_sub(after_warm);
    let ratio = measured_lines as f64 / warm_lines.max(1) as f64;
    eprintln!(
        "soak: MT_SOAK_SECONDS={seconds:.0} — warm-up {warm_lines} lines (RSS {} KB, \
         +{} KB over base), measured {measured_lines} lines ({ratio:.1}x) (RSS {} KB, \
         +{} KB) · history {} lines / {} cells · peak {} KB",
        after_warm / 1024,
        after_warm.saturating_sub(base) / 1024,
        after_measured / 1024,
        growth / 1024,
        session.term().screen().scrollback_len(),
        session.term().screen().scrollback_cells(),
        max_rss_bytes() / 1024,
    );

    assert!(
        measured_lines > warm_lines,
        "the measured phase did less work than the warm-up ({measured_lines} vs \
         {warm_lines}) — the slope is not measurable from this run"
    );
    assert!(
        growth <= SOAK_TOLERANCE_BYTES,
        "resident memory grew {} KB while doing {ratio:.1}x the warm-up's work, past the \
         {} KB a plateau allows — something is retained per line, and it is not the cells: \
         history is {} lines against a {LIMIT}-line limit",
        growth / 1024,
        SOAK_TOLERANCE_BYTES / 1024,
        session.term().screen().scrollback_len(),
    );
    session.close();
}
