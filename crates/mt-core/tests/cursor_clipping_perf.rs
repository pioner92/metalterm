//! Release-only allocation and throughput guard for cursor clipping recovery.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::Term;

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

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` came from the paired `alloc` call.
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

const SAMPLES: usize = 7;
const CYCLES_PER_SAMPLE: usize = 20_000;
const CURSOR_CYCLE: &[u8] = b"\x1b[999;999H\x1b[999A\x1b[999B\x1b[999C\x1b[999D\x1b[999G\x1b[999d";

fn median(mut values: [u128; SAMPLES]) -> u128 {
    values.sort_unstable();
    values[SAMPLES / 2]
}

#[test]
fn cursor_clipping_cycle_is_allocation_free_in_release() {
    if cfg!(debug_assertions) {
        return;
    }

    let mut samples = [0; SAMPLES];
    let mut allocations = 0;
    let mut requested_bytes = 0;
    let mut state_bytes = 0;
    for sample in &mut samples {
        let mut terminal = Term::new(80, 24);
        state_bytes = std::mem::size_of_val(&terminal.state);
        terminal.advance(b"\x1b[?6l", 0);
        terminal.resize(80, 24);
        ALLOCATIONS.store(0, Ordering::Relaxed);
        REQUESTED_BYTES.store(0, Ordering::Relaxed);
        MEASURING.store(true, Ordering::Release);
        let started = Instant::now();
        for _ in 0..CYCLES_PER_SAMPLE {
            terminal.advance(CURSOR_CYCLE, 0);
            terminal.resize(80, 24);
        }
        *sample = started.elapsed().as_nanos();
        MEASURING.store(false, Ordering::Release);
        allocations += ALLOCATIONS.load(Ordering::Relaxed);
        requested_bytes += REQUESTED_BYTES.load(Ordering::Relaxed);
    }

    let median_ns = median(samples);
    let throughput = (CYCLES_PER_SAMPLE as u128 * 1_000_000_000) / median_ns;
    eprintln!(
        "cursor-clipping-perf samples_ns={samples:?} median_ns={median_ns} throughput_cycles_per_s={throughput} allocations={allocations} requested_bytes={requested_bytes} term_bytes={} state_bytes={}",
        std::mem::size_of::<Term>(),
        state_bytes,
    );
    assert_eq!(allocations, 0, "cursor clipping cycle allocated");
    assert_eq!(
        requested_bytes, 0,
        "cursor clipping cycle requested heap bytes"
    );
}
