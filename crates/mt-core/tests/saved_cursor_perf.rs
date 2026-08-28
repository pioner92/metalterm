//! Release-mode guardrail for the DECSC/DECRC saved-cursor hot path.
//!
//! Keep this harness independent of the saved-state representation: it drives the public
//! terminal byte API, so the same executable shape measures both the baseline and every
//! candidate implementation. Run with `cargo test -p mt-core --release --test
//! saved_cursor_perf -- --nocapture --test-threads=1`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::Term;
use mt_core::screen::Screen;
use mt_core::term::TermState;

const SAMPLE_COUNT: usize = 7;
const TIMED_ROUND_TRIPS: usize = 1_000_000;
const ALLOCATION_ROUND_TRIPS: usize = 100_000;
const ROUND_TRIP: &[u8] = b"\x1b7\x1b[2;2H\x1b8";

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);

struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: CountingAllocator = CountingAllocator;

fn run_round_trips(term: &mut Term, count: usize) {
    for _ in 0..count {
        term.advance(black_box(ROUND_TRIP), 0);
    }
    black_box(term.state.cursor());
}

fn measured_allocations(term: &mut Term, count: usize) -> (usize, usize) {
    let calls_before = ALLOCATIONS.load(Ordering::Relaxed);
    let bytes_before = ALLOCATED_BYTES.load(Ordering::Relaxed);
    run_round_trips(term, count);
    (
        ALLOCATIONS.load(Ordering::Relaxed) - calls_before,
        ALLOCATED_BYTES.load(Ordering::Relaxed) - bytes_before,
    )
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release-only saved-cursor performance measurement"
)]
fn saved_cursor_release_performance_and_ram_contract() {
    assert!(
        !cfg!(debug_assertions),
        "saved-cursor timings require --release"
    );

    let mut term = Term::new(80, 24);
    run_round_trips(&mut term, 10_000);

    let (allocation_count, allocated_bytes) =
        measured_allocations(&mut term, ALLOCATION_ROUND_TRIPS);
    assert_eq!(
        (allocation_count, allocated_bytes),
        (0, 0),
        "DECSC/DECRC must allocate neither objects nor bytes"
    );

    let mut samples_ns = [0.0; SAMPLE_COUNT];
    for sample in &mut samples_ns {
        let started = Instant::now();
        run_round_trips(&mut term, TIMED_ROUND_TRIPS);
        *sample = started.elapsed().as_secs_f64() * 1_000_000_000.0 / TIMED_ROUND_TRIPS as f64;
    }
    let mut sorted = samples_ns;
    sorted.sort_by(f64::total_cmp);
    let median_ns = sorted[SAMPLE_COUNT / 2];
    let throughput_mops = 1_000.0 / median_ns;

    println!("saved_cursor_samples_ns_per_round_trip={samples_ns:?}");
    println!("saved_cursor_median_ns_per_round_trip={median_ns:.3}");
    println!("saved_cursor_median_million_round_trips_per_second={throughput_mops:.3}");
    println!("saved_cursor_allocations={allocation_count}");
    println!("saved_cursor_allocated_bytes={allocated_bytes}");
    println!("size_of_Term={}", size_of::<Term>());
    println!("size_of_TermState={}", size_of::<TermState>());
    println!("size_of_Screen={}", size_of::<Screen>());
}
