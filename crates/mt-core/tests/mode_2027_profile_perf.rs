//! Release-mode measurement for the one-time MetalTerm mode-2027 profile application.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::screen::Screen;
use mt_core::term::TermState;
use mt_core::{Session, Term};

const SAMPLE_COUNT: usize = 7;
const TIMED_CONSTRUCTIONS: usize = 20_000;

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

#[test]
fn mode_2027_profile_layout_measurement() {
    println!("size_of_Term={}", size_of::<Term>());
    println!("size_of_TermState={}", size_of::<TermState>());
    println!("size_of_Session={}", size_of::<Session>());
    println!("size_of_Screen={}", size_of::<Screen>());
}

fn allocations() -> (usize, usize) {
    (
        ALLOCATIONS.load(Ordering::Relaxed),
        ALLOCATED_BYTES.load(Ordering::Relaxed),
    )
}

fn construct_profiled(count: usize) {
    for _ in 0..count {
        let mut term = Term::new(80, 24);
        term.apply_metalterm_profile();
        black_box(&mut term);
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release-only mode-2027 product-profile measurement"
)]
fn mode_2027_product_profile_release_performance_and_ram_contract() {
    assert!(!cfg!(debug_assertions), "profile timings require --release");

    construct_profiled(100);

    let mut term = Term::new(80, 24);
    let before = allocations();
    term.apply_metalterm_profile();
    let after = allocations();
    let profile_allocations = after.0 - before.0;
    let profile_allocated_bytes = after.1 - before.1;
    assert_eq!(
        (profile_allocations, profile_allocated_bytes),
        (0, 0),
        "the O(1) product profile must allocate neither objects nor bytes"
    );
    black_box(&mut term);

    let mut samples_ns = [0.0; SAMPLE_COUNT];
    for sample in &mut samples_ns {
        let started = Instant::now();
        construct_profiled(TIMED_CONSTRUCTIONS);
        *sample = started.elapsed().as_secs_f64() * 1_000_000_000.0 / TIMED_CONSTRUCTIONS as f64;
    }
    let mut sorted = samples_ns;
    sorted.sort_by(f64::total_cmp);
    let median_ns = sorted[SAMPLE_COUNT / 2];
    let throughput = 1_000_000_000.0 / median_ns;

    println!("mode_2027_profile_samples_ns_per_initialization={samples_ns:?}");
    println!("mode_2027_profile_median_ns_per_initialization={median_ns:.3}");
    println!("mode_2027_profile_initializations_per_second={throughput:.3}");
    println!("mode_2027_profile_allocations={profile_allocations}");
    println!("mode_2027_profile_allocated_bytes={profile_allocated_bytes}");
}
