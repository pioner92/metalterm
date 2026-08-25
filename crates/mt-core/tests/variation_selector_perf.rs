use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mt_core::term::TermState;
use mt_core::width::GraphemeState;
use mt_core::{SourceCell, Term};

struct CountingAllocator;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static REQUESTED_BYTES: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        REQUESTED_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        REQUESTED_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        REQUESTED_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy)]
struct Measurement {
    elapsed: Duration,
    allocations: u64,
    requested_bytes: u64,
}

fn measure(action: impl FnOnce()) -> Measurement {
    ALLOCATIONS.store(0, Ordering::SeqCst);
    REQUESTED_BYTES.store(0, Ordering::SeqCst);
    let started = Instant::now();
    action();
    let elapsed = started.elapsed();
    Measurement {
        elapsed,
        allocations: ALLOCATIONS.load(Ordering::SeqCst),
        requested_bytes: REQUESTED_BYTES.load(Ordering::SeqCst),
    }
}

fn ns_per(elapsed: Duration, operations: usize) -> f64 {
    elapsed.as_secs_f64() * 1_000_000_000.0 / operations as f64
}

fn repeated_terminal_sample(
    columns: u16,
    input: &[u8],
    iterations: usize,
    operations_per_iteration: usize,
) -> (f64, u64, u64) {
    let mut term = Term::new(columns, 2);
    term.advance(b"\x1b[?2027h", 0);
    for _ in 0..64 {
        term.advance(input, 0);
    }
    let measurement = measure(|| {
        for _ in 0..iterations {
            term.advance(black_box(input), 0);
        }
        black_box(term.cursor());
    });
    (
        ns_per(measurement.elapsed, iterations * operations_per_iteration),
        measurement.allocations,
        measurement.requested_bytes,
    )
}

fn ascii_sample() -> (f64, u64, u64) {
    const ASCII: &[u8; 512] = &[b'A'; 512];
    const ITERATIONS: usize = 2_000;

    let mut term = Term::new(1_024, 2);
    for _ in 0..64 {
        term.advance(b"\r", 0);
        term.advance(ASCII, 0);
    }
    assert_eq!(term.state.screen.cluster_storage_bytes(), 0);
    assert_eq!(term.state.screen.cluster_count(), 0);
    let measurement = measure(|| {
        for _ in 0..ITERATIONS {
            term.advance(black_box(b"\r"), 0);
            term.advance(black_box(ASCII), 0);
        }
        black_box(term.cursor());
    });
    assert_eq!(term.state.screen.cluster_storage_bytes(), 0);
    assert_eq!(term.state.screen.cluster_count(), 0);
    (
        ns_per(measurement.elapsed, ITERATIONS * ASCII.len()),
        measurement.allocations,
        measurement.requested_bytes,
    )
}

fn emoji_combining_sample() -> (f64, u64, u64) {
    const INPUT: &str = "\r👩🏽\u{200d}💻e\u{301}\u{308}🇺🇸";
    repeated_terminal_sample(32, INPUT.as_bytes(), 10_000, 9)
}

fn non_selector_unicode_sample() -> (f64, u64, u64) {
    const INPUT: &str = "\rαжé→";
    repeated_terminal_sample(32, INPUT.as_bytes(), 100_000, 4)
}

fn valid_selector_sample() -> (f64, u64, u64) {
    const SELECTORS_PER_ITERATION: usize = 128;
    const ITERATIONS: usize = 5_000;
    let input = format!("\r{}", "❤\u{fe0f}".repeat(SELECTORS_PER_ITERATION));
    repeated_terminal_sample(256, input.as_bytes(), ITERATIONS, SELECTORS_PER_ITERATION)
}

fn selector_scaling_sample(selectors: usize) -> Measurement {
    let input = "❤\u{fe0f}".repeat(selectors);
    let mut term = Term::new(16_384, 2);
    term.advance(b"\x1b[?2027h", 0);
    term.advance(input.as_bytes(), 0);
    term.advance(b"\r\x1b[2J\x1b[H", 0);
    let measurement = measure(|| {
        term.advance(black_box(input.as_bytes()), 0);
        black_box(term.cursor());
    });
    black_box(term.state.screen.cluster_count());
    measurement
}

#[test]
fn structure_and_ascii_ram_contract() {
    assert!(size_of::<SourceCell>() <= 40);
    assert_eq!(size_of::<GraphemeState>(), 2);
    let term = Term::new(200, 50);
    assert_eq!(term.state.screen.cluster_storage_bytes(), 0);
    assert_eq!(term.state.screen.cluster_count(), 0);
    assert_eq!(term.state.screen.cluster_payload_bytes(), 0);
    eprintln!(
        "S063 sizes source_cell={} grapheme_state={} term_state={} term={}",
        size_of::<SourceCell>(),
        size_of::<GraphemeState>(),
        size_of::<TermState>(),
        size_of::<Term>()
    );
}

#[test]
#[ignore = "release-only S063 performance and allocation sample"]
#[allow(clippy::assertions_on_constants)]
fn release_sample() {
    assert!(
        !cfg!(debug_assertions),
        "run the performance sample in release mode"
    );

    let label =
        std::env::var("MT_VARIATION_SELECTOR_PERF_LABEL").unwrap_or_else(|_| "sample".to_string());
    let section =
        std::env::var("MT_VARIATION_SELECTOR_PERF_SECTION").unwrap_or_else(|_| "all".to_string());

    if section != "scale" {
        let (ascii_ns, ascii_allocations, ascii_bytes) = ascii_sample();
        let (emoji_ns, emoji_allocations, emoji_bytes) = emoji_combining_sample();
        let (unicode_ns, unicode_allocations, unicode_bytes) = non_selector_unicode_sample();
        let (selector_ns, selector_allocations, selector_bytes) = valid_selector_sample();
        eprintln!(
            "S063 {label} ascii_ns_per_scalar={ascii_ns:.6} ascii_allocations={ascii_allocations} ascii_requested_bytes={ascii_bytes} emoji_ns_per_scalar={emoji_ns:.6} emoji_allocations={emoji_allocations} emoji_requested_bytes={emoji_bytes} unicode_ns_per_scalar={unicode_ns:.6} unicode_allocations={unicode_allocations} unicode_requested_bytes={unicode_bytes} selector_ns_per_selector={selector_ns:.6} selector_allocations={selector_allocations} selector_requested_bytes={selector_bytes}"
        );
        if section == "hot" {
            return;
        }
    }

    let small = selector_scaling_sample(4_096);
    let large = selector_scaling_sample(8_192);
    let ratio = large.elapsed.as_secs_f64() / small.elapsed.as_secs_f64();
    eprintln!(
        "S063 {label} repeated_selector_ns_4096={} repeated_selector_allocations_4096={} repeated_selector_requested_bytes_4096={} repeated_selector_ns_8192={} repeated_selector_allocations_8192={} repeated_selector_requested_bytes_8192={} ratio={ratio:.6}",
        small.elapsed.as_nanos(),
        small.allocations,
        small.requested_bytes,
        large.elapsed.as_nanos(),
        large.allocations,
        large.requested_bytes,
    );
}
