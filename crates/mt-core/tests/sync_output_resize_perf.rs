//! Release-only guardrail for the DEC synchronized-output resize transition.
//!
//! The measured cycle is deliberately a same-grid resize: window managers can report that
//! while dragging, and libghostty-vt repairs only register state in that case.  This keeps the
//! hot path distinct from the separately covered reflow allocation and makes an accidental
//! allocation in the `?2026h → resize → write → query` path immediately observable.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::Term;
use mt_core::screen::Screen;
use mt_core::term::TermState;

const SAMPLE_COUNT: usize = 9;
const CYCLES_PER_SAMPLE: usize = 50_000;
const ENABLE: &[u8] = b"\x1b[?2026h";
const QUERY: &[u8] = b"\x1b[?2026$p";
const DISABLE: &[u8] = b"\x1b[?2026l";

struct CountingAllocator;

static MEASURING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static REQUESTED_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            REQUESTED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: forwards the allocation request unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            REQUESTED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: forwards the allocation request unchanged to the system allocator.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` came from the paired allocation call.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            REQUESTED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        }
        // SAFETY: forwards the reallocation request unchanged to the system allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn cycle(term: &mut Term) {
    term.advance(black_box(ENABLE), 0);
    term.resize(80, 24);
    term.advance(black_box(b"\rS012"), 0);
    term.advance(black_box(QUERY), 0);
    term.state.reply.clear();
    term.advance(black_box(DISABLE), 0);
    black_box(term.state.synchronized_output());
}

fn median(mut values: [u128; SAMPLE_COUNT]) -> u128 {
    values.sort_unstable();
    values[SAMPLE_COUNT / 2]
}

fn high_water_rss_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` names enough writable storage for `getrusage`, and successful return
    // initializes the complete structure.
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    // SAFETY: asserted-success `getrusage` initialized `usage` above.
    let max_rss = unsafe { usage.assume_init().ru_maxrss };
    let max_rss = u64::try_from(max_rss).expect("resident set size is non-negative");
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        max_rss
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        max_rss * 1024
    }
}

#[test]
#[cfg(debug_assertions)]
fn sync_output_resize_layout_measurement() {
    println!("size_of_Term={}", size_of::<Term>());
    println!("size_of_TermState={}", size_of::<TermState>());
    println!("size_of_Screen={}", size_of::<Screen>());
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release-only synchronized-output resize performance measurement"
)]
fn sync_output_resize_hot_path_is_allocation_free() {
    if cfg!(debug_assertions) {
        panic!("synchronized-output resize timings require --release");
    }

    println!("size_of_Term={}", size_of::<Term>());
    println!("size_of_TermState={}", size_of::<TermState>());
    println!("size_of_Screen={}", size_of::<Screen>());

    let mut samples = [0; SAMPLE_COUNT];
    let mut allocations = 0;
    let mut requested_bytes = 0;

    for sample in &mut samples {
        let mut term = Term::new(80, 24);
        let cold_rss = high_water_rss_bytes();
        for _ in 0..128 {
            cycle(&mut term);
        }
        let steady_rss = high_water_rss_bytes();

        ALLOCATIONS.store(0, Ordering::Relaxed);
        REQUESTED_BYTES.store(0, Ordering::Relaxed);
        MEASURING.store(true, Ordering::Release);
        let started = Instant::now();
        for _ in 0..CYCLES_PER_SAMPLE {
            cycle(&mut term);
        }
        *sample = started.elapsed().as_nanos();
        MEASURING.store(false, Ordering::Release);
        allocations += ALLOCATIONS.load(Ordering::Relaxed);
        requested_bytes += REQUESTED_BYTES.load(Ordering::Relaxed);
        println!(
            "sync_output_resize_rss_bytes cold={cold_rss} steady={steady_rss} peak={}",
            high_water_rss_bytes()
        );
    }

    let median_ns = median(samples);
    let throughput = (CYCLES_PER_SAMPLE as u128 * 1_000_000_000) / median_ns;
    println!("sync_output_resize_samples_ns={samples:?}");
    println!("sync_output_resize_median_ns={median_ns}");
    println!("sync_output_resize_cycles_per_second={throughput}");
    println!("sync_output_resize_allocations={allocations}");
    println!("sync_output_resize_requested_bytes={requested_bytes}");
    assert_eq!(allocations, 0, "synchronized-output resize cycle allocated");
    assert_eq!(
        requested_bytes, 0,
        "synchronized-output resize cycle requested heap bytes"
    );
}
