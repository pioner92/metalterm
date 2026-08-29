//! Release-mode guardrail for compact mouse mode state and encoding.
//!
//! Run with `cargo test -p mt-core --release --test mouse_state_perf -- --nocapture
//! --test-threads=1`. Each timing round interleaves rejection, one-event SGR encoding, a
//! fixed press/drag/release/wheel SGR corpus and a complete transition/query cycle so machine
//! drift affects all workloads together.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::mouse::{Button, MouseEvent, MouseModifiers, Tracking, encode, encode_pixels};
use mt_core::term::TermState;
use mt_core::{Session, Term};

const SAMPLE_COUNT: usize = 7;
const REJECTION_OPS: usize = 4_000_000;
const SGR_OPS: usize = 1_000_000;
const SGR_CORPUS_OPS: usize = 1_000_000;
const SGR_PIXEL_OPS: usize = 1_000_000;
const CYCLE_OPS: usize = 50_000;
const ALLOCATION_OPS: usize = 10_000;
const MAX_REGRESSION: f64 = 1.02;
const BASELINE_REJECTION_NS: f64 = 1.644_572_75;
const BASELINE_SGR_NS: f64 = 7.234_292;
const BASELINE_CYCLE_NS: f64 = 985.750_82;
const TRANSITION_QUERY_CYCLE: &[u8] = b"\x1b[?9;1000;1002;1003;1006h\
    \x1b[?9$p\x1b[?1000$p\x1b[?1002$p\x1b[?1003$p\x1b[?1006$p\
    \x1b[?1006;1003;1002;1000;9l\
    \x1b[?9$p\x1b[?1000$p\x1b[?1002$p\x1b[?1003$p\x1b[?1006$p";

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

fn configured_sgr() -> Tracking {
    let mut tracking = Tracking::default();
    assert!(tracking.set_mode(1000, true));
    assert!(tracking.set_mode(1006, true));
    tracking
}

fn reject_no_mouse(count: usize, out: &mut Vec<u8>) {
    let tracking = Tracking::default();
    for _ in 0..count {
        out.clear();
        black_box(encode(
            black_box(tracking),
            MouseEvent::Press,
            Button::Left,
            41,
            7,
            MouseModifiers::default(),
            out,
        ));
    }
    black_box(out.len());
}

fn encode_sgr(count: usize, out: &mut Vec<u8>) {
    let tracking = configured_sgr();
    for _ in 0..count {
        out.clear();
        black_box(encode(
            black_box(tracking),
            MouseEvent::Press,
            Button::Left,
            41,
            7,
            MouseModifiers::default(),
            out,
        ));
    }
    assert_eq!(out, b"\x1b[<0;42;8M");
    black_box(out.len());
}

fn encode_sgr_corpus(count: usize, out: &mut Vec<u8>) {
    let mut tracking = configured_sgr();
    assert!(tracking.set_mode(1002, true));
    for event in 0..count {
        let (kind, button, col, row, modifiers) = match event & 3 {
            0 => (
                MouseEvent::Press,
                Button::Left,
                0,
                0,
                MouseModifiers::default(),
            ),
            1 => (
                MouseEvent::Drag,
                Button::Right,
                640,
                359,
                MouseModifiers {
                    shift: true,
                    alt: false,
                    control: true,
                },
            ),
            2 => (
                MouseEvent::Release,
                Button::Middle,
                12_799,
                7_199,
                MouseModifiers {
                    shift: false,
                    alt: true,
                    control: false,
                },
            ),
            _ => (
                MouseEvent::Wheel,
                Button::WheelDown,
                u16::MAX,
                4_095,
                MouseModifiers {
                    shift: true,
                    alt: true,
                    control: true,
                },
            ),
        };
        out.clear();
        black_box(encode(
            black_box(tracking),
            kind,
            button,
            col,
            row,
            modifiers,
            out,
        ));
    }
    assert_eq!(out, b"\x1b[<93;65536;4096M");
    black_box(out.len());
}

fn encode_sgr_pixel_corpus(count: usize, out: &mut Vec<u8>) {
    let mut tracking = Tracking::default();
    assert!(tracking.set_mode(1002, true));
    assert!(tracking.set_mode(1016, true));
    for event in 0..count {
        let (kind, button, x, y, modifiers) = match event & 3 {
            0 => (
                MouseEvent::Press,
                Button::Left,
                0,
                0,
                MouseModifiers::default(),
            ),
            1 => (
                MouseEvent::Drag,
                Button::Right,
                640,
                359,
                MouseModifiers {
                    shift: true,
                    alt: false,
                    control: true,
                },
            ),
            2 => (
                MouseEvent::Release,
                Button::Middle,
                12_799,
                7_199,
                MouseModifiers {
                    shift: false,
                    alt: true,
                    control: false,
                },
            ),
            _ => (
                MouseEvent::Wheel,
                Button::WheelDown,
                u32::MAX,
                600_001,
                MouseModifiers {
                    shift: true,
                    alt: true,
                    control: true,
                },
            ),
        };
        out.clear();
        black_box(encode_pixels(
            black_box(tracking),
            kind,
            button,
            x,
            y,
            modifiers,
            out,
        ));
    }
    assert_eq!(out, b"\x1b[<93;4294967295;600001M");
    black_box(out.len());
}

fn transition_query_cycles(term: &mut Term, count: usize) {
    for _ in 0..count {
        term.state.reply.clear();
        term.advance(black_box(TRANSITION_QUERY_CYCLE), 0);
    }
    black_box(term.state.reply.len());
}

fn measure_allocations<F: FnOnce()>(run: F) -> (usize, usize) {
    let before = allocations();
    run();
    let after = allocations();
    (after.0 - before.0, after.1 - before.1)
}

fn ns_per_op<F: FnOnce()>(count: usize, run: F) -> f64 {
    let started = Instant::now();
    run();
    started.elapsed().as_secs_f64() * 1_000_000_000.0 / count as f64
}

fn median(samples: [f64; SAMPLE_COUNT]) -> f64 {
    let mut sorted = samples;
    sorted.sort_by(f64::total_cmp);
    sorted[SAMPLE_COUNT / 2]
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "release-only mouse state performance measurement"
)]
fn mouse_state_release_performance_and_ram_contract() {
    let mut out = Vec::with_capacity(32);
    let mut term = Term::new(80, 24);
    reject_no_mouse(10_000, &mut out);
    encode_sgr(10_000, &mut out);
    encode_sgr_corpus(10_000, &mut out);
    transition_query_cycles(&mut term, 100);

    let rejection_allocations = measure_allocations(|| reject_no_mouse(ALLOCATION_OPS, &mut out));
    let sgr_allocations = measure_allocations(|| encode_sgr(ALLOCATION_OPS, &mut out));
    let sgr_corpus_allocations =
        measure_allocations(|| encode_sgr_corpus(ALLOCATION_OPS, &mut out));
    let cycle_allocations =
        measure_allocations(|| transition_query_cycles(&mut term, ALLOCATION_OPS));

    let mut rejection_samples = [0.0; SAMPLE_COUNT];
    let mut sgr_samples = [0.0; SAMPLE_COUNT];
    let mut sgr_corpus_samples = [0.0; SAMPLE_COUNT];
    let mut cycle_samples = [0.0; SAMPLE_COUNT];
    for sample in 0..SAMPLE_COUNT {
        rejection_samples[sample] =
            ns_per_op(REJECTION_OPS, || reject_no_mouse(REJECTION_OPS, &mut out));
        sgr_samples[sample] = ns_per_op(SGR_OPS, || encode_sgr(SGR_OPS, &mut out));
        sgr_corpus_samples[sample] = ns_per_op(SGR_CORPUS_OPS, || {
            encode_sgr_corpus(SGR_CORPUS_OPS, &mut out);
        });
        cycle_samples[sample] = ns_per_op(CYCLE_OPS, || {
            transition_query_cycles(&mut term, CYCLE_OPS);
        });
    }

    encode_sgr_pixel_corpus(10_000, &mut out);
    let sgr_pixel_allocations =
        measure_allocations(|| encode_sgr_pixel_corpus(ALLOCATION_OPS, &mut out));
    let mut sgr_pixel_samples = [0.0; SAMPLE_COUNT];
    for sample in &mut sgr_pixel_samples {
        *sample = ns_per_op(SGR_PIXEL_OPS, || {
            encode_sgr_pixel_corpus(SGR_PIXEL_OPS, &mut out);
        });
    }

    let rejection_median = median(rejection_samples);
    let sgr_median = median(sgr_samples);
    let sgr_corpus_median = median(sgr_corpus_samples);
    let sgr_pixel_median = median(sgr_pixel_samples);
    let cycle_median = median(cycle_samples);
    assert_eq!(
        rejection_allocations,
        (0, 0),
        "no-mouse rejection must allocate neither objects nor bytes"
    );
    assert_eq!(
        sgr_allocations,
        (0, 0),
        "preallocated SGR encoding must allocate neither objects nor bytes"
    );
    assert_eq!(
        sgr_corpus_allocations,
        (0, 0),
        "preallocated fixed SGR event corpus must allocate neither objects nor bytes"
    );
    assert_eq!(
        sgr_pixel_allocations,
        (0, 0),
        "preallocated SGR-pixel event corpus must allocate neither objects nor bytes"
    );
    assert_eq!(
        cycle_allocations,
        (0, 0),
        "mouse set/reset/query cycles must allocate neither objects nor bytes"
    );
    assert!(
        rejection_median <= BASELINE_REJECTION_NS * MAX_REGRESSION,
        "no-mouse rejection regressed beyond 2%: {rejection_median:.6} ns"
    );
    assert!(
        sgr_median <= BASELINE_SGR_NS * MAX_REGRESSION,
        "SGR encoding regressed beyond 2%: {sgr_median:.6} ns"
    );
    assert!(
        cycle_median <= BASELINE_CYCLE_NS * MAX_REGRESSION,
        "transition/query cycle regressed beyond 2%: {cycle_median:.6} ns"
    );
    assert!(
        sgr_pixel_median <= 25.0,
        "SGR-pixel fixed event corpus exceeded 25 ns/event: {sgr_pixel_median:.6} ns"
    );
    assert_eq!(size_of::<Tracking>(), 2, "compact mouse state grew");
    assert_eq!(size_of::<TermState>(), 2808, "TermState grew from baseline");
    assert_eq!(size_of::<Term>(), 4240, "Term grew from baseline");
    assert_eq!(size_of::<Session>(), 4464, "Session grew from baseline");
    println!("mouse_no_tracking_samples_ns_per_op={rejection_samples:?}");
    println!("mouse_no_tracking_median_ns_per_op={rejection_median:.3}");
    println!(
        "mouse_no_tracking_median_ops_per_second={:.3}",
        1_000_000_000.0 / rejection_median
    );
    println!("mouse_sgr_samples_ns_per_op={sgr_samples:?}");
    println!("mouse_sgr_median_ns_per_op={sgr_median:.3}");
    println!(
        "mouse_sgr_median_ops_per_second={:.3}",
        1_000_000_000.0 / sgr_median
    );
    println!("mouse_sgr_corpus_samples_ns_per_event={sgr_corpus_samples:?}");
    println!("mouse_sgr_corpus_median_ns_per_event={sgr_corpus_median:.3}");
    println!(
        "mouse_sgr_corpus_median_events_per_second={:.3}",
        1_000_000_000.0 / sgr_corpus_median
    );
    println!("mouse_sgr_pixel_samples_ns_per_event={sgr_pixel_samples:?}");
    println!("mouse_sgr_pixel_median_ns_per_event={sgr_pixel_median:.3}");
    println!(
        "mouse_sgr_pixel_median_events_per_second={:.3}",
        1_000_000_000.0 / sgr_pixel_median
    );
    println!("mouse_transition_query_samples_ns_per_cycle={cycle_samples:?}");
    println!("mouse_transition_query_median_ns_per_cycle={cycle_median:.3}");
    println!(
        "mouse_transition_query_median_cycles_per_second={:.3}",
        1_000_000_000.0 / cycle_median
    );
    println!("mouse_no_tracking_allocations={rejection_allocations:?}");
    println!("mouse_sgr_allocations={sgr_allocations:?}");
    println!("mouse_sgr_corpus_allocations={sgr_corpus_allocations:?}");
    println!("mouse_sgr_pixel_allocations={sgr_pixel_allocations:?}");
    println!("mouse_transition_query_allocations={cycle_allocations:?}");
    println!("size_of_Tracking={}", size_of::<Tracking>());
    println!("size_of_TermState={}", size_of::<TermState>());
    println!("size_of_Term={}", size_of::<Term>());
    println!("size_of_Session={}", size_of::<Session>());
}
