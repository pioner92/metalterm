//! Bounded, release-mode evidence harness for S020 cursor clipping.
//!
//! The two measured paths stay separate: same-size reports exercise O(1) cursor recovery,
//! while a narrow/wide cycle forces reflow after a parked wrap and margin recovery.
//! `S020_CURSOR_SCALE` accepts only the three fixed evidence geometry/history points.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::{Term, screen::Screen, term::TermState};

const CYCLES_PER_SAMPLE: usize = 50_000;
const WARM_CYCLES: usize = 256;
const HISTORY_FILL: &[u8; 200] = &[b'x'; 200];

struct CountingAllocator;

static MEASURING: AtomicBool = AtomicBool::new(false);
static ALLOC: AtomicUsize = AtomicUsize::new(0);
static ALLOC_ZEROED: AtomicUsize = AtomicUsize::new(0);
static REALLOC: AtomicUsize = AtomicUsize::new(0);
static REQUESTED_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOC.fetch_add(1, Ordering::Relaxed);
            REQUESTED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: forwards the request unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOC_ZEROED.fetch_add(1, Ordering::Relaxed);
            REQUESTED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: forwards the request unchanged to the system allocator.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` came from a paired allocator call.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            REALLOC.fetch_add(1, Ordering::Relaxed);
            REQUESTED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        }
        // SAFETY: forwards the request unchanged to the system allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy)]
struct Scale {
    label: &'static str,
    cols: u16,
    rows: u16,
    history: usize,
}

fn scale() -> Scale {
    match std::env::var("S020_CURSOR_SCALE").as_deref() {
        Ok("tiny") => Scale {
            label: "1x1-history0",
            cols: 1,
            rows: 1,
            history: 0,
        },
        Ok("large") => Scale {
            label: "200x60-history10000",
            cols: 200,
            rows: 60,
            history: 10_000,
        },
        Ok("medium") | Err(_) => Scale {
            label: "80x24-history1000",
            cols: 80,
            rows: 24,
            history: 1_000,
        },
        Ok(other) => panic!("S020_CURSOR_SCALE must be tiny, medium, or large; got {other}"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AllocationCounts {
    alloc: usize,
    alloc_zeroed: usize,
    realloc: usize,
    requested_bytes: usize,
}

fn reset_counts() {
    ALLOC.store(0, Ordering::Relaxed);
    ALLOC_ZEROED.store(0, Ordering::Relaxed);
    REALLOC.store(0, Ordering::Relaxed);
    REQUESTED_BYTES.store(0, Ordering::Relaxed);
}

fn counts() -> AllocationCounts {
    AllocationCounts {
        alloc: ALLOC.load(Ordering::Relaxed),
        alloc_zeroed: ALLOC_ZEROED.load(Ordering::Relaxed),
        realloc: REALLOC.load(Ordering::Relaxed),
        requested_bytes: REQUESTED_BYTES.load(Ordering::Relaxed),
    }
}

fn high_water_rss_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` is valid writable storage and a zero result initializes it fully.
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    // SAFETY: the successful call above initialized `usage`.
    let bytes = u64::try_from(unsafe { usage.assume_init().ru_maxrss })
        .expect("resident set size is non-negative");
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        bytes
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        bytes * 1024
    }
}

fn fill_history(term: &mut Term, lines: usize) {
    for _ in 0..lines {
        term.advance(HISTORY_FILL, 0);
        term.advance(b"\r\n", 0);
    }
}

fn prepare(scale: Scale) -> Term {
    let mut term = Term::new(scale.cols, scale.rows);
    term.set_history_limit(scale.history);
    fill_history(&mut term, scale.history);
    term.advance(b"\x1b[2;999r\x1b[?6h\x1b[H", 0);
    term
}

fn same_size_cycle(term: &mut Term, scale: Scale) {
    term.begin_batch();
    term.advance(
        black_box(b"\x1b[999;999H\x1b[999A\x1b[999B\x1b[999C\x1b[999D\x1b[999G\x1b[999d"),
        0,
    );
    term.resize(scale.cols, scale.rows);
    black_box(term.finish_batch());
}

fn reflow_cycle(term: &mut Term, scale: Scale) {
    let narrow_cols = if scale.cols == 1 {
        2
    } else {
        scale.cols.saturating_sub(3).max(1)
    };
    let narrow_rows = if scale.rows == 1 {
        2
    } else {
        scale.rows.saturating_sub(1).max(1)
    };
    term.begin_batch();
    term.advance(black_box(b"\x1b[Habcdefgh"), 0);
    term.resize(narrow_cols, narrow_rows);
    term.resize(scale.cols, scale.rows);
    black_box(term.finish_batch());
}

fn measure(
    label: &str,
    mut cycle: impl FnMut(&mut Term),
    scale: Scale,
) -> (u128, AllocationCounts, u64, u64, u64) {
    let mut term = prepare(scale);
    let cold_rss = high_water_rss_bytes();
    for _ in 0..WARM_CYCLES {
        cycle(&mut term);
    }
    let steady_rss = high_water_rss_bytes();
    reset_counts();
    MEASURING.store(true, Ordering::Release);
    let started = Instant::now();
    for _ in 0..CYCLES_PER_SAMPLE {
        cycle(&mut term);
    }
    let elapsed = started.elapsed().as_nanos();
    MEASURING.store(false, Ordering::Release);
    let allocations = counts();
    let peak_rss = high_water_rss_bytes();
    let throughput = (CYCLES_PER_SAMPLE as u128 * 1_000_000_000) / elapsed;
    println!(
        "s020_cursor_clipping axis={label} scale={} cycles={CYCLES_PER_SAMPLE} samples_ns=[{elapsed}] throughput_cycles_per_s={throughput} alloc={} alloc_zeroed={} realloc={} requested_bytes={} rss_cold={} rss_steady={} rss_peak={}",
        scale.label,
        allocations.alloc,
        allocations.alloc_zeroed,
        allocations.realloc,
        allocations.requested_bytes,
        cold_rss,
        steady_rss,
        peak_rss,
    );
    (elapsed, allocations, cold_rss, steady_rss, peak_rss)
}

#[test]
fn cursor_clipping_layout_measurement() {
    println!(
        "s020_cursor_clipping public_layouts term={} term_state={} screen={}",
        size_of::<Term>(),
        size_of::<TermState>(),
        size_of::<Screen>(),
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S020 numerical measurement")]
fn cursor_clipping_release_cpu_alloc_and_ram_measurement() {
    let scale = scale();
    let (_, same_counts, ..) = measure("same-size", |term| same_size_cycle(term, scale), scale);
    assert_eq!(
        same_counts,
        AllocationCounts {
            alloc: 0,
            alloc_zeroed: 0,
            realloc: 0,
            requested_bytes: 0,
        },
        "same-size cursor recovery allocated after warm-up"
    );
    let _ = measure("reflow", |term| reflow_cycle(term, scale), scale);
}
