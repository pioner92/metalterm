//! Release-only S061 performance and allocation harness.
//!
//! The baseline executable is copied before production storage changes and is run
//! interleaved with the result executable. Each invocation emits one sample per hot path;
//! the session card records seven alternating baseline/result invocations and their medians.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[cold]
#[inline(never)]
fn require_release_mode() {
    #[cfg(debug_assertions)]
    panic!("rerun this harness with --release");
}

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

thread_local! {
    // Libtest may run the two tests concurrently. Count only allocations made
    // by the thread whose hot interval is active, not by libtest or its peer.
    static MEASURING: Cell<bool> = const { Cell::new(false) };
}

struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if MEASURING.with(Cell::get) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if MEASURING.with(Cell::get) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            ALLOCATED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        }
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
    MEASURING.with(|measuring| measuring.set(true));
    let started = Instant::now();
    let value = run();
    let elapsed = started.elapsed().as_secs_f64() * 1_000_000_000.0;
    MEASURING.with(|measuring| measuring.set(false));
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
    populate_ascii(&mut screen);
    screen
}

fn populate_ascii(screen: &mut Screen) {
    for row in 0..ROWS {
        for col in 0..COLS {
            screen.put(col, row, 'x', FG, 0, 0, 1);
        }
    }
}

fn repeated_cluster_screen() -> Screen {
    let mut screen = Screen::new(COLS, ROWS, FG);
    let text: Vec<char> = "👨\u{200d}👩".chars().collect();
    let id = screen.intern_cluster(&text).unwrap();
    for row in 0..ROWS {
        for col in 0..COLS {
            screen.set_cluster(col, row, id).unwrap();
        }
    }
    screen
}

fn unique_cluster_screen() -> Screen {
    let mut screen = Screen::new(COLS, ROWS, FG);
    for index in 0..CELLS {
        let text = [char::from_u32(0x1_0000 + index as u32).unwrap(), '\u{200d}'];
        let id = screen.intern_cluster(&text).unwrap();
        screen
            .set_cluster(index as u16 % COLS, index as u16 / COLS, id)
            .unwrap();
    }
    screen
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S061 measurement")]
fn release_sample() {
    require_release_mode();
    assert_eq!(size_of::<ClusterId>(), 4);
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
        cluster_term.state.screen.cluster_storage_bytes(),
        cluster_term.state.screen.cluster_count(),
        size_of::<ClusterId>(),
        size_of::<SourceCell>(),
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S061 resource measurement")]
fn release_storage_resources() {
    require_release_mode();

    let mut ascii = Screen::new(COLS, ROWS, FG);
    let (_, ascii_allocs, ascii_bytes, ()) = measure(|| populate_ascii(&mut ascii));
    assert_eq!((ascii_allocs, ascii_bytes), (0, 0));
    assert_eq!(ascii.cluster_storage_bytes(), 0);
    assert_eq!(ascii.cluster_payload_bytes(), 0);

    let repeated = repeated_cluster_screen();
    assert_eq!(repeated.cluster_storage_bytes(), 40_000);
    assert_eq!(repeated.cluster_count(), 1);
    let clone_repetitions = 100;
    let (repeated_ns, repeated_allocs, repeated_bytes, repeated_sum) = measure(|| {
        let mut sum = 0usize;
        for _ in 0..clone_repetitions {
            let cloned = black_box(repeated.clone());
            sum += cloned.cluster_count();
            black_box(cloned);
        }
        sum
    });
    assert_eq!(repeated_sum, clone_repetitions * repeated.cluster_count());

    let unique = unique_cluster_screen();
    assert_eq!(unique.cluster_count(), CELLS);
    let unique_clone_repetitions = 20;
    let (unique_ns, unique_allocs, unique_bytes, unique_sum) = measure(|| {
        let mut sum = 0usize;
        for _ in 0..unique_clone_repetitions {
            let cloned = black_box(unique.clone());
            sum += cloned.cluster_count();
            black_box(cloned);
        }
        sum
    });
    assert_eq!(
        unique_sum,
        unique_clone_repetitions * unique.cluster_count()
    );

    let mut all_dead = Screen::new(1, 1, FG);
    for index in 0..10_000u32 {
        let text = [char::from_u32(0x1_0000 + index).unwrap(), '\u{200d}'];
        let id = all_dead.intern_cluster(&text).unwrap();
        all_dead.set_cluster(0, 0, id).unwrap();
    }
    all_dead.put(0, 0, 'x', FG, 0, 0, 1);
    let (all_dead_ns, all_dead_allocs, all_dead_bytes, all_dead_report) =
        measure(|| all_dead.compact_clusters().unwrap());
    assert_eq!(
        (all_dead_report.live_entries, all_dead_report.dead_entries),
        (0, 10_000)
    );
    assert_eq!(
        (
            all_dead_report.entries_after,
            all_dead_report.lane_bytes_after
        ),
        (0, 0)
    );

    let mut mixed = unique_cluster_screen();
    for index in CELLS / 2..CELLS {
        mixed.put(index as u16 % COLS, index as u16 / COLS, 'x', FG, 0, 0, 1);
    }
    let (mixed_ns, mixed_allocs, mixed_bytes, mixed_report) =
        measure(|| mixed.compact_clusters().unwrap());
    assert_eq!(
        (mixed_report.live_entries, mixed_report.dead_entries),
        (5_000, 5_000)
    );
    assert_eq!(mixed_report.entries_after, 5_000);
    for index in 0..CELLS / 2 {
        let id = mixed.cluster_at(index as u16 % COLS, index as u16 / COLS);
        assert!(mixed.cluster_text(id).is_some());
    }

    let long_text = format!("x{}", "\u{0301}".repeat(4_096));
    let mut long_term = Term::new(20, 4);
    long_term.advance(b"\x1b[?2027h", 0);
    let (long_ns, long_allocs, long_bytes, ()) = measure(|| {
        for byte in long_text.as_bytes() {
            long_term.advance(std::slice::from_ref(byte), 0);
        }
    });
    assert_eq!(long_term.state.screen.cluster_count(), 1);
    assert_eq!(
        long_term.state.screen.cluster_payload_bytes(),
        4_097 * size_of::<char>()
    );
    assert!(
        long_bytes < 1_000_000,
        "streamed growth must remain linear, measured {long_bytes} requested bytes"
    );

    let mut ingestion = Term::new(20, 4);
    for index in 0..4_096u32 {
        let text = [char::from_u32(0x1_0000 + index).unwrap(), '\u{200d}'];
        ingestion.state.screen.intern_cluster(&text).unwrap();
    }
    ingestion.advance(b"\x1b[Hplain", 0);
    let ingestion_before = (
        ingestion.state.screen.cluster_count(),
        ingestion.state.screen.cluster_payload_bytes(),
    );
    let (ingestion_ns, ingestion_allocs, ingestion_bytes, ()) = measure(|| {
        for _ in 0..1_000 {
            ingestion.advance(b"\x1b[Hplain", 0);
        }
    });
    assert_eq!((ingestion_allocs, ingestion_bytes), (0, 0));
    assert_eq!(
        (
            ingestion.state.screen.cluster_count(),
            ingestion.state.screen.cluster_payload_bytes(),
        ),
        ingestion_before,
        "print/advance must not scan or compact a stale table"
    );

    println!(
        "s061_resources ascii_population_allocs={} ascii_population_bytes={} ascii_cluster_lane_bytes={} ascii_payload_bytes={} repeated_lane_bytes={} repeated_clone_ns_per_clone={:.3} repeated_clone_allocs_per_clone={:.3} repeated_clone_bytes_per_clone={:.3} unique_clone_ns_per_clone={:.3} unique_clone_allocs_per_clone={:.3} unique_clone_bytes_per_clone={:.3} all_dead_compaction_ns={:.3} all_dead_compaction_allocs={} all_dead_compaction_bytes={} all_dead_before_entries={} all_dead_after_entries={} all_dead_before_payload_bytes={} all_dead_after_payload_bytes={} all_dead_before_lane_bytes={} all_dead_after_lane_bytes={} mixed_compaction_ns={:.3} mixed_compaction_allocs={} mixed_compaction_bytes={} mixed_live={} mixed_dead={} mixed_before_payload_bytes={} mixed_after_payload_bytes={} streamed_long_ns={:.3} streamed_long_allocs={} streamed_long_bytes={} streamed_long_entries={} streamed_long_payload_bytes={} ingestion_ns_per_advance={:.3} ingestion_allocs={} ingestion_bytes={} ingestion_entries={} compaction_threshold={}",
        ascii_allocs,
        ascii_bytes,
        ascii.cluster_storage_bytes(),
        ascii.cluster_payload_bytes(),
        repeated.cluster_storage_bytes(),
        repeated_ns / clone_repetitions as f64,
        repeated_allocs as f64 / clone_repetitions as f64,
        repeated_bytes as f64 / clone_repetitions as f64,
        unique_ns / unique_clone_repetitions as f64,
        unique_allocs as f64 / unique_clone_repetitions as f64,
        unique_bytes as f64 / unique_clone_repetitions as f64,
        all_dead_ns,
        all_dead_allocs,
        all_dead_bytes,
        all_dead_report.entries_before,
        all_dead_report.entries_after,
        all_dead_report.payload_bytes_before,
        all_dead_report.payload_bytes_after,
        all_dead_report.lane_bytes_before,
        all_dead_report.lane_bytes_after,
        mixed_ns,
        mixed_allocs,
        mixed_bytes,
        mixed_report.live_entries,
        mixed_report.dead_entries,
        mixed_report.payload_bytes_before,
        mixed_report.payload_bytes_after,
        long_ns,
        long_allocs,
        long_bytes,
        long_term.state.screen.cluster_count(),
        long_term.state.screen.cluster_payload_bytes(),
        ingestion_ns / 1_000.0,
        ingestion_allocs,
        ingestion_bytes,
        ingestion.state.screen.cluster_count(),
        mt_core::CLUSTER_COMPACTION_MIN_DEAD,
    );
}
