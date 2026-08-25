//! Release-only S061 performance and allocation harness.
//!
//! The baseline executable is copied before production storage changes and is run
//! interleaved with the result executable. Each invocation emits one sample per hot path;
//! the session card records seven alternating baseline/result invocations and their medians.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::screen::{Screen, ViewAnchor};
use mt_core::{ClusterId, GridSource, SourceCell, Term};

const COLS: u16 = 200;
const ROWS: u16 = 50;
const CELLS: usize = COLS as usize * ROWS as usize;
const FG: u32 = 0xefec_e7ff;
const ASCII_WRITE_FRAMES: usize = 100;
const VIEWPORT_PASSES: usize = 1_000;
const REFLOW_CYCLES: usize = 24;
const CLUSTER_FRAMES: usize = 200;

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

fn allocations() -> (usize, usize) {
    (
        ALLOCATIONS.load(Ordering::Relaxed),
        ALLOCATED_BYTES.load(Ordering::Relaxed),
    )
}

fn measure<F, T>(run: F) -> (f64, usize, usize, T)
where
    F: FnOnce() -> T,
{
    let before = allocations();
    let started = Instant::now();
    let value = run();
    let elapsed = started.elapsed().as_secs_f64() * 1_000_000_000.0;
    let after = allocations();
    (elapsed, after.0 - before.0, after.1 - before.1, value)
}

fn ascii_frame() -> Vec<u8> {
    let mut frame = Vec::with_capacity(3 + CELLS);
    frame.extend_from_slice(b"\x1b[H");
    frame.resize(frame.capacity(), b'x');
    frame
}

fn cluster_frame() -> Vec<u8> {
    const FAMILY_PREFIX: &[u8] = "👨\u{200d}👩".as_bytes();
    let clusters = CELLS / 2;
    let mut frame = Vec::with_capacity(3 + clusters * FAMILY_PREFIX.len());
    frame.extend_from_slice(b"\x1b[H");
    for _ in 0..clusters {
        frame.extend_from_slice(FAMILY_PREFIX);
    }
    frame
}

fn populated_ascii_screen() -> Screen {
    let mut screen = Screen::new(COLS, ROWS, FG);
    for row in 0..ROWS {
        for col in 0..COLS {
            screen.put(col, row, 'x', FG, 0, 0, 1);
        }
    }
    screen
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S061 measurement")]
fn release_sample() {
    assert!(!cfg!(debug_assertions), "rerun this harness with --release");
    assert!(size_of::<SourceCell>() <= 40);

    let ascii = ascii_frame();
    let mut ascii_term = Term::new(COLS, ROWS);
    ascii_term.advance(&ascii, 0);
    let (ascii_ns, ascii_allocs, ascii_bytes, ascii_cursor) = measure(|| {
        for _ in 0..ASCII_WRITE_FRAMES {
            ascii_term.advance(black_box(&ascii), 0);
        }
        ascii_term.cursor()
    });

    let screen = populated_ascii_screen();
    assert_eq!(screen.cluster_storage_bytes(), 0);
    assert_eq!(screen.cluster_count(), 0);
    let (viewport_ns, viewport_allocs, viewport_bytes, viewport_sum) = measure(|| {
        let mut sum = 0u64;
        for _ in 0..VIEWPORT_PASSES {
            for row in 0..ROWS {
                for col in 0..COLS {
                    if let Some(cell) = GridSource::cell(black_box(&screen), col, row) {
                        sum = sum.wrapping_add(u64::from(cell.ch as u32));
                    }
                }
            }
        }
        sum
    });

    let mut reflow_screen = populated_ascii_screen();
    let (reflow_ns, reflow_allocs, reflow_bytes, reflow_cursor) = measure(|| {
        let mut cursor = (COLS - 1, ROWS - 1);
        for cycle in 0..REFLOW_CYCLES {
            let cols = if cycle % 2 == 0 { COLS - 1 } else { COLS };
            let result = reflow_screen.reflow(cols, ROWS, cursor, None, 0, ViewAnchor::LiveBottom);
            cursor = result.cursor;
        }
        cursor
    });

    let cluster = cluster_frame();
    let mut cluster_term = Term::new(COLS, ROWS);
    cluster_term.advance(b"\x1b[?2027h", 0);
    cluster_term.advance(&cluster, 0);
    let (cluster_ns, cluster_allocs, cluster_bytes, cluster_cursor) = measure(|| {
        for _ in 0..CLUSTER_FRAMES {
            cluster_term.advance(black_box(&cluster), 0);
        }
        cluster_term.cursor()
    });

    black_box((ascii_cursor, viewport_sum, reflow_cursor, cluster_cursor));
    println!(
        "s061_sample ascii_write_ns_per_cell={:.6} ascii_write_allocs={} ascii_write_bytes={} viewport_ns_per_cell={:.6} viewport_allocs={} viewport_bytes={} ascii_reflow_ns_per_cell={:.6} reflow_allocs={} reflow_bytes={} repeated_cluster_ns_per_cluster={:.6} cluster_allocs={} cluster_bytes={} cluster_lane_bytes={} cluster_count={} cluster_id_bytes={} source_cell_bytes={}",
        ascii_ns / (ASCII_WRITE_FRAMES * CELLS) as f64,
        ascii_allocs,
        ascii_bytes,
        viewport_ns / (VIEWPORT_PASSES * CELLS) as f64,
        viewport_allocs,
        viewport_bytes,
        reflow_ns / (REFLOW_CYCLES * CELLS) as f64,
        reflow_allocs,
        reflow_bytes,
        cluster_ns / (CLUSTER_FRAMES * (CELLS / 2)) as f64,
        cluster_allocs,
        cluster_bytes,
        screen.cluster_storage_bytes(),
        screen.cluster_count(),
        size_of::<ClusterId>(),
        size_of::<SourceCell>(),
    );
}
