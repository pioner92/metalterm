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
//! That table is the historical starting point. Re-measured on 2026-08-21 after the
//! bounded-row, early-repaint, run-store and exact-history-reuse work, the shared oracle
//! corpus reported `mt-core` at **123.6 / 141.1 MB/s** (whole / 64 KB). On the same date,
//! dispatching borrowed printable ASCII runs directly from the local `vte` fork raised a
//! fresh shared-oracle reading to **171.3 / 171.5 MB/s**, versus Alacritty at **107.4 /
//! 110.6**, qwertty at **333.8 / 343.6**, and Rio at **460.1 / 471.0**. The standalone
//! A/B varied with laptop load but moved from **153.3 / 153.1** to **174.1 / 179.7 MB/s**;
//! later bulk runs reached **182–186 MB/s**. Per-pass allocations fell from **22 505 to
//! 9 034** (**5.8 MB requested**) without retaining spare history capacity. These are a
//! dated measurement record, not thresholds asserted by the test.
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
//!
//! # What the second test is for, and why D1's own line needed correcting
//!
//! A single throughput number says a change helped or hurt; it does not say what to change.
//! `where_the_time_goes` decomposes the same corpus, and the first run of it moved stream
//! D's target. The plan's D1 reads "bulk decoding up to the next control sequence instead of
//! a per-byte step" — but `vte` already does exactly that: `advance_ground` finds the next
//! ESC with `memchr` and validates the whole printable run as UTF-8 in one call. Measured
//! against a no-op `Perform` (in a scratch crate, since `vte` cannot be a dev-dependency
//! here) that scan runs at **465–943 MB/s** on this corpus: the parser is **~2%** of the
//! time. The decomposition below reaches the same 2% by subtraction, without needing `vte`.
//!
//! Where the time went, and where it goes now — 200x50, M3 Max, release:
//!
//! | | before, ms of 110 | after, ms of 17 |
//! | --- | --- | --- |
//! | 25 000 line feeds | 89.6 (**84%**) | 7.9 (46%) |
//! | printing 1 045 000 chars | 13.7 (13%) | 8.5 (50%) |
//! | the parser itself | ~2 (2%) | ~0.7 (4%) |
//! | whole stream | **10.3 MB/s** | **63.3 MB/s** |
//!
//! A line feed cost **~3.7 µs** because a full-screen scroll moved the grid: 49 rows x 200
//! cells x 16 B = 157 KB per feed, 3.92 GB over the corpus. `bare copy` below is the control
//! that said this was the move and not some per-cell pass hiding behind it — a plain
//! `copy_within` on that exact shape cost 3147 ns against the real scroll's 3721, so 85% of
//! a scroll was already the irreducible `memmove` at ~62 GB/s. (Those two are the original
//! pre-row-ring readings and were taken with the control a field too wide; they are left as
//! the historical record they are, not re-derived.) Tuning it could not help; only not
//! moving the cells could, which is the row ring in `screen.rs` (`row_base`). The control is
//! kept because it is still the thing that says the scroll is no longer paying for a move:
//! **a feed is 343 ns against a bare copy's 2255** — best of 6, release, M3 Max, re-measured
//! by R1d on today's tree together with the shape fix below.
//!
//! **What those two numbers replaced, and why they are not comparable to it.** They read
//! `328` and `3300`, taken when `CellShape` still carried `birth_ms` and moved 20 B a cell.
//! Measured back to back against this same tree (METHOD §7, `git stash`, N = 6): with the old
//! 20 B control the bare copy is **3109 ns**, with the corrected 16 B control **2255 ns**. So
//! the drop from 3300 is two effects and the row separates them — ~6% of machine drift, and
//! ~27% of the control no longer moving a field the cell had already given up. The feed
//! itself is untouched by either (334 ns against the old control, 343 against the new: the
//! control does not measure the scroll, it bounds it), and the bandwidth the line prints
//! stays ~63–65 GB/s across both widths, which is the check that the arithmetic and the
//! `memmove` still agree.
//!
//! Blanking the row the scroll exposes then became the cost, at ~2.7 ns per column, and that
//! is the whole-row fast path in `erase_cells_inner`. Printing was then what was left, and
//! that is what D1 turned out to actually mean: a printable run collected and written in one
//! pass (`TermState::print_run` → `Screen::put_run`) rather than a character at a time,
//! 11.4 → 8.1 ns a character.
//!
//! The earlier 8.1 ns ablation was the floor of the per-cell path at that point. Hoisting
//! occupancy/extent/damage bookkeeping to the run, making the repaint verdict irreversible
//! as soon as its threshold is crossed, and stripping dead animation work after that verdict
//! lowered the first 2026-08-21 reading to **4.5 ns per printable character**. Passing the
//! printable ASCII slice through `Perform` without materialising `Vec<char>` then brought
//! repeated readings to **3.0–3.2 ns**. The same runs measured line feeds at **83–90 ns**;
//! further work still targets cell/row layout rather than replacing the already-SIMD-scanning
//! parser automaton.
//!
//! # best-of-5 against best-of-6, and which figures are which (`R1d-01`)
//!
//! `RUNS` was **5** until 2026-08-18, one short of the N ≥ 6 METHOD §7 requires for an A/B.
//! Every figure above and in `REPAIR.md`/`BACKLOG.md` taken before that date is therefore a
//! best-of-5 — except R1d's own `343 ns` / `2255 ns` pair, which met §7 by running the whole
//! stand six times and taking the best across runs.
//!
//! **The change does not re-baseline them.** `best_of` is a minimum, so a min over six
//! samples can only be less than or equal to a min over five of the same distribution: the
//! constant can lower a time and can never raise one. Measured back to back, `git stash` on
//! this file alone, three pairs, release, worktree `r9d-measurement-gates`, load average
//! 5.6 with no compiler running (whole stream, MB/s):
//!
//! | pair | RUNS = 6 | RUNS = 5 | difference |
//! | ---: | ---: | ---: | ---: |
//! | 1 | 48.1 | 44.7 | +7.6% |
//! | 2 | 57.5 | 54.9 | +4.7% |
//! | 3 | 56.4 | 56.9 | **−0.9%** |
//!
//! The sign flips in pair 3, and the spread between pairs of the *same* configuration is
//! 48.1 → 57.5, **+20%** — several times any A-vs-B difference. So the answer to "do the
//! numbers move" is: not by more than this machine drifts between two runs of identical
//! code, which is the drift METHOD §7 was written about (63.3 and 57.6 MB/s in one session).
//! Nothing above needs re-measuring; what needed fixing was the protocol, not the readings.
//!
//! Keep both tests honest about each other: they are serialised through `STAND`, because two
//! timing tests running on the same cores measure the other one as well as themselves.
//!
//! # Why this stand may drive a bare `Term`, when `fuzz.rs`'s RAM stand may not (R9d-03)
//!
//! A bare `Term` now makes the irreversible repaint decision as soon as the threshold is
//! crossed, so its rewrite-index vector stays bounded by the live grid even without the
//! product's batch boundary. RAM stands still use `Term::begin_batch`/`finish_batch` to
//! reproduce the shipped lifecycle. This stand reports **time** and an
//! **allocation count**, and R9i measured both channels against the boundary, interleaved
//! best-of-6 in one process, release, load < 2.0, three invocations: bare 58.9/59.8/61.1
//! against batched 57.8/59.6/58.6 MB/s whole-stream (chunked 58.5/58.9/58.8 vs
//! 57.9/58.9/58.0) — 0–4% apart with no stable sign, under the 14–20% this machine drifts
//! between runs of identical code. So the bare shape stands **here**, because it keeps
//! every figure comparable to the four-engine stand in `mt-oracle`, which drives every
//! foreign engine equally bare.

use mt_core::Term;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The recorded stand: viewport 200×50, 10 000 lines of history.
const COLS: u16 = 200;
const ROWS: u16 = 50;
const LINES: usize = 20_000;
const CHUNK: usize = 64 * 1024;
/// **6, not 5** (`R1d-01`). METHOD §7 requires N ≥ 6 for any A/B, and `best_of` takes the
/// min of `RUNS`, so every figure this file printed before 2026-08-18 was a best-of-5 —
/// one sample short of the protocol its own header cites. R1d met §7 the other way, by
/// running the whole stand six times and taking the best across runs (30 samples), and
/// recorded that raising the constant "alters every future reading and is not this row's
/// call". It is this row's call: raised here, and the effect measured back to back rather
/// than assumed. See the header's "best-of-5 against best-of-6" paragraph.
const RUNS: u32 = 6;
/// A fresh `cargo test` process can begin in a transient post-build machine state. Six roughly
/// 7 ms samples did not outlive that state: the whole-stream lane read slow while the
/// immediately-following chunked lane and process rerun were warm. Prime with the same corpus
/// outside every timer so the unchanged best-of-six measures steady parser work. Sustained
/// throughput below the unchanged 160 MB/s limit still affects every sample and fails the gate;
/// this warmup neither measures cold-start latency nor identifies the transient's root cause.
const WARMUP_MIN: Duration = Duration::from_millis(250);
/// `size_of::<screen::Cell>()`. Named because it is read in two places — the control's own
/// shape assert and the bandwidth line — and it was the second of those that let the
/// control drift a whole field away from the cell without anything going red (R2y-02).
const CELL_BYTES: usize = 12;

/// Cargo runs the tests in one binary in parallel, and two benchmarks sharing the cores
/// report each other's contention as their own cost. Held for the whole of each test.
static STAND: Mutex<()> = Mutex::new(());

/// Counts allocations, because "and the allocation count" is half of what the plan accepts a
/// stream D change with, and `Instant` cannot see an allocation that is fast.
///
/// Global to the process, so it is only read under `STAND` and only around a section that
/// allocates on one thread.
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
/// Requested allocation bytes beside the call count. This is allocator churn, not retained
/// RAM: it answers whether an arena could remove meaningful traffic before we accept the
/// capacity it would retain.
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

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

fn warm_for<F: FnMut()>(minimum: Duration, mut run: F) -> u32 {
    let started = Instant::now();
    let mut passes = 0;
    while passes < RUNS || started.elapsed() < minimum {
        run();
        passes += 1;
    }
    passes
}

fn warm_parser(stream: &[u8]) -> u32 {
    warm_for(WARMUP_MIN, || {
        let mut term = Term::new(COLS, ROWS);
        term.advance(stream, 0);
        std::hint::black_box(term);
    })
}

/// Allocations made by one pass, not by the best of N — the count is deterministic where the
/// timing is not, so averaging it would only hide a change that happens on some runs.
fn allocations_of<F: FnMut()>(mut run: F) -> (usize, usize) {
    let before_calls = ALLOCS.load(Ordering::Relaxed);
    let before_bytes = ALLOCATED_BYTES.load(Ordering::Relaxed);
    run();
    (
        ALLOCS.load(Ordering::Relaxed) - before_calls,
        ALLOCATED_BYTES.load(Ordering::Relaxed) - before_bytes,
    )
}

fn require_release() {
    #[cfg(debug_assertions)]
    panic!("this is a debug build and the number would be meaningless — rerun with --release");
}

#[derive(Clone, Copy)]
#[repr(C)]
struct LayoutCell16 {
    ch: u32,
    fg: u32,
    bg: u32,
    flags: u16,
    ext: u8,
    written: u8,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct LayoutCell12 {
    scalar_meta: u32,
    fg_flags: u32,
    bg_flags: u32,
}

impl LayoutCell12 {
    #[inline]
    fn new(ch: u32, fg: u32, bg: u32, flags: u16, ext: u8, written: bool) -> Self {
        debug_assert!(ch <= 0x10_ffff && ext < 8);
        debug_assert!(fg & 0xff == 0xff);
        debug_assert!(bg == 0 || bg & 0xff == 0xff);
        Self {
            scalar_meta: ch
                | (u32::from(ext) << 21)
                | (u32::from(written) << 24)
                | (u32::from(bg != 0) << 25),
            fg_flags: (fg >> 8) | (u32::from(flags as u8) << 24),
            bg_flags: (bg >> 8) | (u32::from((flags >> 8) as u8) << 24),
        }
    }

    #[inline]
    fn matches(self, ch: u32, fg: u32, bg: u32, flags: u16, ext: u8) -> bool {
        self.scalar_meta & 0x03ff_ffff
            == ch | (u32::from(ext) << 21) | (1 << 24) | (u32::from(bg != 0) << 25)
            && self.fg_flags == (fg >> 8) | (u32::from(flags as u8) << 24)
            && self.bg_flags == (bg >> 8) | (u32::from((flags >> 8) as u8) << 24)
    }
}

/// Cache-layout ablation for the next parser step. This deliberately measures only the
/// compare/store kernel; a full model refactor is accepted only if this lower bound wins.
#[test]
#[ignore = "measurement: run with --release, see this file's header"]
fn cell_layout_ablation() {
    require_release();
    let _stand = STAND.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(std::mem::size_of::<LayoutCell16>(), 16);
    assert_eq!(std::mem::size_of::<LayoutCell12>(), 12);

    const CELLS: usize = 200 * 50;
    const WRITES: usize = 1_045_000;
    const FG: u32 = 0xefec_e7ff;
    const BG: u32 = 0x1717_1cff;
    const FLAGS: u16 = 0x4838;
    const EXT: u8 = 3;

    let mut wide = vec![
        LayoutCell16 {
            ch: 32,
            fg: FG,
            bg: BG,
            flags: FLAGS,
            ext: EXT,
            written: 1,
        };
        CELLS
    ];
    let mut packed = vec![LayoutCell12::new(32, FG, BG, FLAGS, EXT, true); CELLS];

    let wide_time = best_of(|| {
        let mut changed = 0usize;
        for n in 0..WRITES {
            let i = n % CELLS;
            let ch = 33 + (n as u32 & 63);
            let old = wide[i];
            if old.written != 0
                && old.ch == ch
                && old.fg == FG
                && old.bg == BG
                && old.flags == FLAGS
                && old.ext == EXT
            {
                continue;
            }
            wide[i] = LayoutCell16 {
                ch,
                fg: FG,
                bg: BG,
                flags: FLAGS,
                ext: EXT,
                written: 1,
            };
            changed += 1;
        }
        std::hint::black_box(changed);
        std::hint::black_box(&wide);
    });
    let packed_time = best_of(|| {
        let mut changed = 0usize;
        for n in 0..WRITES {
            let i = n % CELLS;
            let ch = 33 + (n as u32 & 63);
            let old = packed[i];
            if old.matches(ch, FG, BG, FLAGS, EXT) {
                continue;
            }
            packed[i] = LayoutCell12::new(ch, FG, BG, FLAGS, EXT, true);
            changed += 1;
        }
        std::hint::black_box(changed);
        std::hint::black_box(&packed);
    });

    println!(
        "cell layout kernel: 16 B {:6.2} ns/write, 12 B {:6.2} ns/write ({:+.1}%), grid {} -> {} KB",
        wide_time * 1e9 / WRITES as f64,
        packed_time * 1e9 / WRITES as f64,
        (wide_time / packed_time - 1.0) * 100.0,
        CELLS * 16 / 1024,
        CELLS * 12 / 1024,
    );
}

/// THR-01: tier A, and until this test existed nothing asserted it. `COLS`, `ROWS`, `LINES`,
/// `CHUNK` and `RUNS` all together are the "recorded conditions" every MB/s figure in this
/// file and in `REPAIR.md`/`BACKLOG.md` is a reading *under* — change any one silently and
/// the numbers keep printing, just about a different stand. Injecting all five at once
/// (`COLS`→100, `ROWS`→25, `LINES`→5 000, `RUNS`→1) left the measurement tests themselves
/// green (`3 passed; 0 failed`, just 43% faster numbers) because none of them reads its own
/// constants back. Runs with a plain `cargo test` — no `--release` needed, nothing timed.
#[test]
fn the_stand_keeps_the_conditions_the_recorded_numbers_were_taken_under() {
    assert_eq!(
        (COLS, ROWS, LINES, CHUNK, RUNS),
        (200, 50, 20_000, 64 * 1024, 6),
        "the parse stand's conditions moved — every MB/s figure taken under the old ones is \
         no longer comparable to a fresh run; re-measure (R2) before trusting either"
    );
    assert_eq!(
        WARMUP_MIN,
        Duration::from_millis(250),
        "the post-build preconditioning window moved; revalidate a fresh-compile first run"
    );

    let stream = build_output();
    assert_eq!(
        stream.len(),
        1_135_000,
        "the corpus byte length drifted — ORT-05's cross-check in mt-oracle reads this same \
         number"
    );
    let lines = stream.iter().filter(|&&b| b == b'\n').count();
    assert_eq!(
        lines, 25_000,
        "20 000 LINES (records) is 25 000 line feeds, not 20 000 lines: `build_output` \
         emits one \\r\\n for seven of its eight per-record shapes and THREE for case 3 \
         (the ' | ' / source line / caret triplet) — 20000 * (7*1 + 1*3) / 8 = 25000"
    );
}

#[test]
fn warmup_policy_requires_both_the_run_count_and_elapsed_window() {
    let mut calls = 0;
    let passes = warm_for(Duration::ZERO, || calls += 1);
    assert_eq!(passes, RUNS);
    assert_eq!(calls, RUNS);

    let minimum = Duration::from_millis(1);
    let started = Instant::now();
    let passes = warm_for(minimum, || std::hint::black_box(()));
    assert!(passes >= RUNS);
    assert!(started.elapsed() >= minimum);
}

#[test]
#[ignore = "measurement: run with --release, see this file's header"]
fn parser_throughput() {
    require_release();
    let _stand = STAND.lock().unwrap_or_else(|e| e.into_inner());

    let stream = build_output();
    // Not `{LINES}`: that is the record count, and `build_output` emits three `\r\n` for
    // one shape in eight — 20 000 records is 25 000 lines, and the banner said 20 000 for
    // long enough that THR-01 found no assertion anywhere catching the gap (25% under).
    let lines = stream.iter().filter(|&&b| b == b'\n').count();
    println!(
        "corpus {} bytes over {lines} lines, grid {COLS}x{ROWS}",
        stream.len()
    );
    let warmup_passes = warm_parser(&stream);
    println!(
        "warmup {warmup_passes} passes over the fixed corpus (minimum {} ms)",
        WARMUP_MIN.as_millis()
    );

    let whole = best_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&stream, 0);
    });
    let (allocations, allocated_bytes) = allocations_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&stream, 0);
    });
    println!(
        "whole stream : {:6.1} MB/s   (recorded 2026-08-14: 16 MB/s)   {allocations} allocations, {:.1} MB requested",
        megabytes_per_second(stream.len(), whole),
        allocated_bytes as f64 / (1024.0 * 1024.0),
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

/// The same corpus, taken apart, so a change can be aimed instead of guessed at.
///
/// Each part is the whole corpus with everything else removed, not an estimate: the line
/// feeds alone, the printable characters alone, and a bare `copy_within` of the shape a
/// full-screen scroll moves. They sum to within a few percent of the whole, and what is left
/// over is the parser — which is how this stand reports `vte`'s share without being able to
/// name `vte`.
#[test]
#[ignore = "measurement: run with --release, see this file's header"]
fn where_the_time_goes() {
    require_release();
    let _stand = STAND.lock().unwrap_or_else(|e| e.into_inner());

    let stream = build_output();
    let feed_count = stream.iter().filter(|&&b| b == b'\n').count();

    let whole = best_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&stream, 0);
    });

    // Scrolling alone. Blank rows carry no cells into history, so this isolates the move
    // and the blanking without the per-line allocation a line with content also pays.
    let feeds: Vec<u8> = b"\r\n".repeat(feed_count);
    let feeds_only = best_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&feeds, 0);
    });
    let (feed_allocations, _) = allocations_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&feeds, 0);
    });
    // THR-09: nothing guarded the `STAND` mutex itself. `ALLOCS` is a process-global
    // counter, and without serialisation a sibling timing test running concurrently in the
    // same binary is counted too — measured, a deterministic count went to 10227–10922, a
    // 500x error, while every run still printed `test result: ok`. Not asserted against a
    // fixed number: that count moved between two sessions on this same machine class (21
    // recorded, 22 measured fresh here) without any change to `STAND`, so an exact
    // equality would go red on a future toolchain or CPU for reasons unrelated to the
    // mutex — precisely the false red REMEDIATION exists to avoid. The invariant that
    // actually holds is determinism *under no contention*: the same section run twice back
    // to back allocates identically, and a 500x-scale corruption cannot land on the same
    // wrong number twice by chance, so two equal reads plus a loose ceiling is a stronger,
    // more portable signal than pinning today's exact count. This assertion is the guard:
    // it only catches a removed mutex when these `#[ignore]`d tests run TOGETHER at the
    // default thread count (the file's own header names that as the normal invocation); it
    // is blind under `--test-threads=1`, which serialises the binary by construction and
    // proves nothing about `STAND`.
    let (feed_allocations_repeat, _) = allocations_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&feeds, 0);
    });
    assert_eq!(
        feed_allocations, feed_allocations_repeat,
        "the feeds-only allocation count is not even deterministic against itself, back to \
         back in the same test — a sibling timing test is very likely running concurrently \
         because something removed the STAND lock (THR-09)"
    );
    assert!(
        feed_allocations < 100,
        "feeds-only allocations ({feed_allocations}) are an order of magnitude above any \
         plausible reading for this corpus — the STAND lock looks removed (THR-09), \
         contaminating this count with a sibling test's allocations"
    );

    // Printing alone: every escape and control byte stripped, so the same characters are
    // written but the screen only scrolls when a 200-column row fills. Those wraps are still
    // scrolls, so they are subtracted below rather than left inside the per-character cost —
    // uncorrected they inflate it from ~13 ns to ~32.
    let printable = strip_controls(&stream);
    let wraps = printable.len() / usize::from(COLS);
    let printing_and_wraps = best_of(|| {
        let mut term = Term::new(COLS, ROWS);
        term.advance(&printable, 0);
    });
    let printing = printing_and_wraps - feeds_only / feed_count as f64 * wraps as f64;

    let bare = bare_scroll_cost(feed_count);

    println!(
        "corpus {} bytes, {} printable, {feed_count} line feeds",
        stream.len(),
        printable.len()
    );
    println!("whole corpus          : {:7.1} ms", whole * 1e3);
    println!(
        "  {feed_count} line feeds   : {:7.1} ms  {:5.1}%  = {:6.0} ns each   ({feed_allocations} allocations)",
        feeds_only * 1e3,
        feeds_only / whole * 100.0,
        feeds_only / feed_count as f64 * 1e9
    );
    println!(
        "  {} chars       : {:7.1} ms  {:5.1}%  = {:6.1} ns each   (wraps subtracted)",
        printable.len(),
        printing * 1e3,
        printing / whole * 100.0,
        printing / printable.len() as f64 * 1e9
    );
    println!(
        "  parser, by subtraction: {:7.1} ms  {:5.1}%",
        (whole - feeds_only - printing) * 1e3,
        (whole - feeds_only - printing) / whole * 100.0
    );
    println!(
        "  bare copy_within control: {:5.1} ms  = {:6.0} ns each, {:.0} GB/s of the {:.0} ns scroll",
        bare * 1e3,
        bare / feed_count as f64 * 1e9,
        (usize::from(ROWS) - 1) as f64 * f64::from(COLS) * CELL_BYTES as f64 * feed_count as f64
            / bare
            / 1e9,
        feeds_only / feed_count as f64 * 1e9
    );

    // Not a threshold on the numbers — a machine under load must not turn this into a red
    // suite. The one thing asserted is that the decomposition adds up, because a part that
    // has stopped measuring what it names is how this plan's worst readings happened.
    let accounted = feeds_only + printing;
    assert!(
        accounted < whole * 1.05,
        "the parts ({:.1} ms) exceed the whole ({:.1} ms) — one of them is measuring \
         something the whole corpus does not do",
        accounted * 1e3,
        whole * 1e3
    );
}

/// What the synthetic corpus is worth as a stand-in for the programs people run.
///
/// The corpus above is shaped build output, and it was shaped to exercise the thing stream D
/// was told to optimise. That makes it a fine before/after ruler and a poor witness to what a
/// terminal actually receives, so this asks the nine recorded pty streams of the E2 corpus
/// the one question that decides whether D2 — a fast path for CSI parameters — is worth
/// writing: **how much of a real stream is escape sequences at all?**
///
/// The parser cannot cost more than the bytes it parses. On the synthetic corpus escapes are
/// a twentieth of the stream and the parser measured 4% of the time, so D2's ceiling there is
/// a fraction of a fraction. A vim redraw is a different shape — addressing and SGR around
/// every fragment — and if escapes are a third of those bytes then D2 is a different
/// proposition. This prints both so the decision is made on the number.
#[test]
#[ignore = "measurement: run with --release, see this file's header"]
fn what_a_real_stream_is_made_of() {
    require_release();
    let _stand = STAND.lock().unwrap_or_else(|e| e.into_inner());

    let dir =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../mt-shell/tests/fixtures");
    let mut streams: Vec<(String, Vec<u8>)> = Vec::new();
    for name in [
        "claude-welcome",
        "vim-open",
        "vim-resize",
        "nvim-open",
        "less-page",
        "pager-over-history",
        "screen-status",
        "git-diff",
        "git-log-resize",
    ] {
        let mut joined = Vec::new();
        for part in 0..4 {
            let path = dir.join(format!("{name}.{part}.bytes"));
            match std::fs::read(&path) {
                Ok(bytes) => joined.extend_from_slice(&bytes),
                Err(_) => break,
            }
        }
        // `claude-welcome` is stored without a part number.
        if joined.is_empty()
            && let Ok(bytes) = std::fs::read(dir.join(format!("{name}.bytes")))
        {
            joined = bytes;
        }
        assert!(
            !joined.is_empty(),
            "{name}: no bytes found — the corpus moved and this measurement is reading nothing, \
             which is the failure mode that looks like agreement"
        );
        streams.push((name.to_string(), joined));
    }

    println!(
        "{:<20} {:>8} {:>10} {:>10}",
        "stream", "bytes", "in escapes", "printable"
    );
    let (mut all_bytes, mut all_escaped) = (0usize, 0usize);
    for (name, bytes) in &streams {
        let escaped = bytes_inside_escapes(bytes);
        all_bytes += bytes.len();
        all_escaped += escaped;
        println!(
            "{name:<20} {:>8} {:>9.1}% {:>9.1}%",
            bytes.len(),
            escaped as f64 / bytes.len() as f64 * 100.0,
            (bytes.len() - escaped) as f64 / bytes.len() as f64 * 100.0,
        );
    }

    let synthetic = build_output();
    let synthetic_escaped = bytes_inside_escapes(&synthetic);
    println!(
        "\n{:<20} {:>8} {:>9.1}%",
        "recorded streams",
        all_bytes,
        all_escaped as f64 / all_bytes as f64 * 100.0
    );
    println!(
        "{:<20} {:>8} {:>9.1}%   <- the corpus the before/after numbers are taken on",
        "synthetic build",
        synthetic.len(),
        synthetic_escaped as f64 / synthetic.len() as f64 * 100.0
    );

    // Throughput on the real streams, replayed to a comparable size.
    //
    // All of them into the same 200x50 grid, *not* the geometry each was captured against:
    // that makes the columns comparable to each other and to the synthetic corpus, at the
    // cost of not reproducing each capture's own wrapping. These are rough figures for
    // orientation — the before/after ruler is the synthetic corpus, which is deterministic.
    println!();
    for (name, bytes) in &streams {
        let repeats = (1 << 20) / bytes.len().max(1);
        let mut stream = Vec::with_capacity(bytes.len() * repeats);
        for _ in 0..repeats {
            stream.extend_from_slice(bytes);
        }
        let seconds = best_of(|| {
            let mut term = Term::new(COLS, ROWS);
            term.advance(&stream, 0);
        });
        println!(
            "{name:<20} {:>8.1} MB/s",
            megabytes_per_second(stream.len(), seconds)
        );
    }
}

/// Bytes that are part of an escape sequence rather than text, counting the introducer.
///
/// Deliberately crude — it walks ESC to a final byte and treats OSC as running to BEL or ST.
/// It is measuring a proportion to decide whether an optimisation is worth writing, not
/// parsing anything, and being a few bytes out on a string terminator cannot change that
/// answer.
fn bytes_inside_escapes(stream: &[u8]) -> usize {
    let mut escaped = 0;
    let mut i = 0;
    while i < stream.len() {
        if stream[i] != 0x1b {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        let osc = matches!(
            stream.get(i),
            Some(b']') | Some(b'P') | Some(b'^') | Some(b'_')
        );
        if osc {
            while i < stream.len() && stream[i] != 0x07 && stream[i] != 0x1b {
                i += 1;
            }
            // The ST is `ESC \`; step over both when that is how it ended.
            if stream.get(i) == Some(&0x1b) {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            while i < stream.len() && !(0x40..=0x7e).contains(&stream[i]) {
                i += 1;
            }
            i += 1;
        }
        escaped += i.min(stream.len()) - start;
    }
    escaped
}

/// The corpus with every escape sequence and control byte removed.
fn strip_controls(stream: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(stream.len());
    let mut i = 0;
    while i < stream.len() {
        match stream[i] {
            0x1b => {
                // Every escape in this corpus is a CSI, which ends on its final byte.
                while i < stream.len() && !(0x40..=0x7e).contains(&stream[i]) {
                    i += 1;
                }
                i += 1;
            }
            b if b >= 0x20 && b != 0x7f => {
                out.push(b);
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// What a full-screen scroll costs if it does nothing but move the cells.
///
/// The control that separates "the scroll is a `memmove`" from "the scroll has a per-cell
/// pass in it". Both are linear in the column count, so the width sweep alone cannot tell
/// them apart; this can. The stand-in must carry the real cell's fields — a `repr(C)` here
/// pads and overstates the move.
fn bare_scroll_cost(feed_count: usize) -> f64 {
    // Never read: only its size and its move cost are the point.
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct CellShape {
        scalar_meta: u32,
        fg_flags: u32,
        bg_flags: u32,
    }
    // Field-for-field `screen::Cell` (`screen.rs:315`). It carried a sixth field,
    // `birth_ms: u32`, for as long as the cell did; D3 moved that out to `Screen::birth`
    // and the control was not followed across, so it spent that time measuring a 20-byte
    // move against a 16-byte cell — **wider** than what it claims to bound, having been
    // recorded as 40% narrow before the field left (`REPAIR.md` §8.3, SCR-07). Both widths
    // The real cell is now three packed words; the size assertion below keeps this
    // bandwidth control tied to that representation.
    assert_eq!(
        std::mem::size_of::<CellShape>(),
        CELL_BYTES,
        "the control has drifted from the real cell and no longer bounds anything"
    );

    let cols = usize::from(COLS);
    let rows = usize::from(ROWS);
    let filled = CellShape {
        scalar_meta: 1,
        fg_flags: 2,
        bg_flags: 3,
    };
    let blanked = CellShape {
        scalar_meta: 4,
        fg_flags: 5,
        bg_flags: 6,
    };
    let mut grid = vec![filled; cols * rows];
    let moved = (rows - 1) * cols;

    best_of(|| {
        for _ in 0..feed_count {
            grid.copy_within(cols..cols + moved, 0);
            grid[moved..].fill(blanked);
            std::hint::black_box(&mut grid);
        }
    })
}
