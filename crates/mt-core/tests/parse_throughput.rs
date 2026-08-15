//! Parser throughput, the measurement stream D is not allowed to proceed without.
//!
//! The plan's rule for stream D is that every change arrives with a before/after number and
//! an allocation count. The 16–17 MB/s on record came from a one-off harness during the
//! engine comparison and is not in this repository, so there was nothing to measure
//! *against*. This is that stand, reproducing the recorded conditions so the numbers stay
//! comparable to the four foreign engines measured beside them:
//!
//! | | `mt-core` | alacritty | libghostty | qwertty | rio |
//! | --- | --- | --- | --- | --- | --- |
//! | whole stream | 16 MB/s | 60 | **337** | 202 | 197 |
//! | 64 KB chunks | 17 MB/s | 60 | **314** | 170–197 | 218 |
//!
//! ```text
//! cargo test --release -p mt-core --test parse_throughput -- --ignored --nocapture
//! ```
//!
//! **`--release` is not optional and the test says so rather than trusting you.** A debug
//! build parses roughly an order of magnitude slower; a number taken there and written down
//! as a baseline would make the first real optimisation look like a tenfold win and any
//! later debug run look like a catastrophic regression. Same family as every other false
//! reading this plan has collected — the reader that sees nothing, the probe that skips
//! without a device — so it is refused loudly rather than annotated quietly.
//!
//! No criterion, no divan: `mt-core` has no dev-dependencies at all and that is an invariant
//! of the workspace, not an oversight. Best-of-N over `Instant` is enough here — the signal
//! sought is tens of percent, not one.

use mt_core::Term;
use std::time::Instant;

/// The recorded stand: viewport 200×50, 10 000 lines of history.
const COLS: u16 = 200;
const ROWS: u16 = 50;
const LINES: usize = 20_000;
const CHUNK: usize = 64 * 1024;
const RUNS: u32 = 5;

/// Twenty thousand lines of build output, deterministic and free of any real path.
///
/// Shaped rather than random: real build output is mostly printable ASCII in long runs with
/// SGR bursts at the line head, which is exactly the shape a bulk-decode fast path is
/// supposed to exploit. Feeding random bytes would measure the escape-parsing corner and
/// report no gain from the change stream D is about.
fn build_output() -> Vec<u8> {
    let mut out = Vec::with_capacity(2 << 20);
    for i in 0..LINES {
        match i % 8 {
            0 => out.extend_from_slice(b"\x1b[32m   Compiling\x1b[0m mt-core v0.1.0\r\n"),
            1 => out.extend_from_slice(
                b"    \x1b[1mwarning\x1b[0m: unused variable `n`, consider prefixing it\r\n",
            ),
            2 => out.extend_from_slice(b"   --> crates/mt-core/src/term.rs:1421:9\r\n"),
            3 => out.extend_from_slice(
                b"     |\r\n1421 |         let n = self.rows() - 1;\r\n     |             ^\r\n",
            ),
            4 => out.extend_from_slice(
                b"\x1b[36mnote\x1b[0m: `#[warn(unused)]` on by default, and this line is \
                  long enough to exercise a printable run of some hundreds of bytes rather \
                  than a dozen\r\n",
            ),
            5 => out.extend_from_slice(b"\x1b[33m   Building\x1b[0m [====>      ] 41/97\r\n"),
            6 => out.extend_from_slice(b"    Finished `release` profile in 12.44s\r\n"),
            _ => out.extend_from_slice(b"\r\n"),
        }
    }
    out
}

fn megabytes_per_second(bytes: usize, seconds: f64) -> f64 {
    bytes as f64 / seconds / (1024.0 * 1024.0)
}

/// Best of N, because the mean is the wrong statistic on a loaded laptop: a slow run is
/// scheduler noise on top of the work, never the work being faster than it is.
fn best_of<F: FnMut()>(mut run: F) -> f64 {
    let mut best = f64::INFINITY;
    for _ in 0..RUNS {
        let started = Instant::now();
        run();
        best = best.min(started.elapsed().as_secs_f64());
    }
    best
}

#[test]
#[ignore = "measurement: run with --release, see this file's header"]
fn parser_throughput() {
    assert!(
        !cfg!(debug_assertions),
        "this is a debug build and the number would be meaningless — rerun with --release"
    );

    let stream = build_output();
    println!("corpus {} bytes over {LINES} lines, grid {COLS}x{ROWS}", stream.len());

    let whole = best_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&stream, 0);
    });
    println!(
        "whole stream : {:6.1} MB/s   (recorded 2026-08-14: 16 MB/s)",
        megabytes_per_second(stream.len(), whole)
    );

    let chunked = best_of(|| {
        let mut term = Term::new(COLS, ROWS);
        for chunk in stream.chunks(CHUNK) {
            term.advance(chunk, 0);
        }
    });
    println!(
        "64 KB chunks : {:6.1} MB/s   (recorded 2026-08-14: 17 MB/s)",
        megabytes_per_second(stream.len(), chunked)
    );
}
