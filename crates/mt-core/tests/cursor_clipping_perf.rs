//! Immutable release harness for S020F cursor/reflow residual parity.
//!
//! One process emits one sample so immutable base/final executables can be run in
//! strictly interleaved matched pairs. Select a phase with `S020F_PHASE` and an axis
//! with `S020F_AXIS`; normal test-suite runs leave the measurement dormant.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::Term;

const WARM_CYCLES: usize = 256;
const SAME_SIZE_CYCLES: usize = 50_000;
const BLANK_RECOVERY_CYCLES: usize = 50_000;
const LIVE_SAVED_CYCLES: usize = 20_000;
const ALTERNATE_CYCLES: usize = 20_000;
const SCALING_SAME_SIZE_CYCLES: usize = 50_000;
const CUP_999: &[u8] = b"\x1b[999;999H";

struct CountingAllocator;

static MEASURING: AtomicBool = AtomicBool::new(false);
static ALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOC_ZEROED_CALLS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_ZEROED_BYTES: AtomicUsize = AtomicUsize::new(0);
static REALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static REALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static DEALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static DEALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: forwards the allocation request unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOC_ZEROED_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_ZEROED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: forwards the allocation request unchanged to the system allocator.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if MEASURING.load(Ordering::Relaxed) {
            DEALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            DEALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: `ptr` and `layout` came from the paired allocation call.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            REALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            REALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        }
        // SAFETY: forwards the reallocation request unchanged to the system allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy)]
enum Axis {
    SameSize,
    BlankRecovery,
    LiveSaved,
    Alternate,
}

impl Axis {
    fn from_env() -> Option<Self> {
        match std::env::var("S020F_AXIS").ok()?.as_str() {
            "same-size" => Some(Self::SameSize),
            "blank-recovery" => Some(Self::BlankRecovery),
            "live-saved" => Some(Self::LiveSaved),
            "alternate" => Some(Self::Alternate),
            value => panic!("unknown S020F_AXIS={value}"),
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::SameSize => "same-size",
            Self::BlankRecovery => "blank-recovery",
            Self::LiveSaved => "live-saved",
            Self::Alternate => "alternate",
        }
    }

    const fn cycles(self) -> usize {
        match self {
            Self::SameSize => SAME_SIZE_CYCLES,
            Self::BlankRecovery => BLANK_RECOVERY_CYCLES,
            Self::LiveSaved => LIVE_SAVED_CYCLES,
            Self::Alternate => ALTERNATE_CYCLES,
        }
    }

    const fn ram_cycles(self) -> usize {
        match self {
            Self::SameSize | Self::BlankRecovery => 2_048,
            Self::LiveSaved | Self::Alternate => 512,
        }
    }

    fn terminal(self) -> Term {
        let mut term = Term::new(8, 4);
        match self {
            Self::SameSize | Self::BlankRecovery => term.advance(CUP_999, 0),
            Self::LiveSaved => term.advance(b"\x1b[Habcdefgh\x1b7", 0),
            Self::Alternate => term.advance(b"\x1b[?1049h", 0),
        }
        term
    }

    #[inline(never)]
    fn cycle(self, term: &mut Term) {
        match self {
            Self::SameSize => {
                term.advance(black_box(CUP_999), 0);
                term.resize(8, 4);
            }
            Self::BlankRecovery => {
                term.advance(black_box(CUP_999), 0);
                term.resize(5, 3);
                term.resize(8, 4);
            }
            Self::LiveSaved => {
                term.resize(5, 3);
                term.resize(8, 4);
                term.resize(5, 3);
                term.advance(black_box(b"\x1b8"), 0);
                term.resize(8, 4);
            }
            Self::Alternate => {
                term.advance(black_box(b"\x1b[H\x1b[2Jabcdefgh"), 0);
                term.resize(8, 4);
                term.resize(5, 3);
                term.resize(8, 4);
                term.advance(black_box(b"\x1b[H\x1b[2J12345678Z"), 0);
                term.resize(5, 3);
                term.resize(8, 4);
            }
        }
        black_box(term.cursor());
        black_box(term.state.wrap_pending());
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AllocationMetrics {
    alloc: usize,
    alloc_bytes: usize,
    alloc_zeroed: usize,
    alloc_zeroed_bytes: usize,
    realloc: usize,
    realloc_bytes: usize,
    dealloc: usize,
    dealloc_bytes: usize,
}

fn reset_allocations() {
    ALLOC_CALLS.store(0, Ordering::Relaxed);
    ALLOC_BYTES.store(0, Ordering::Relaxed);
    ALLOC_ZEROED_CALLS.store(0, Ordering::Relaxed);
    ALLOC_ZEROED_BYTES.store(0, Ordering::Relaxed);
    REALLOC_CALLS.store(0, Ordering::Relaxed);
    REALLOC_BYTES.store(0, Ordering::Relaxed);
    DEALLOC_CALLS.store(0, Ordering::Relaxed);
    DEALLOC_BYTES.store(0, Ordering::Relaxed);
}

fn allocation_metrics() -> AllocationMetrics {
    AllocationMetrics {
        alloc: ALLOC_CALLS.load(Ordering::Relaxed),
        alloc_bytes: ALLOC_BYTES.load(Ordering::Relaxed),
        alloc_zeroed: ALLOC_ZEROED_CALLS.load(Ordering::Relaxed),
        alloc_zeroed_bytes: ALLOC_ZEROED_BYTES.load(Ordering::Relaxed),
        realloc: REALLOC_CALLS.load(Ordering::Relaxed),
        realloc_bytes: REALLOC_BYTES.load(Ordering::Relaxed),
        dealloc: DEALLOC_CALLS.load(Ordering::Relaxed),
        dealloc_bytes: DEALLOC_BYTES.load(Ordering::Relaxed),
    }
}

fn warm(axis: Axis, term: &mut Term) {
    for _ in 0..WARM_CYCLES {
        axis.cycle(term);
    }
}

fn measure_cpu(axis: Axis) {
    let mut term = axis.terminal();
    warm(axis, &mut term);
    let cycles = axis.cycles();
    let started = Instant::now();
    for _ in 0..cycles {
        axis.cycle(&mut term);
    }
    let elapsed_ns = started.elapsed().as_nanos();
    let throughput = (cycles as u128 * 1_000_000_000) / elapsed_ns;
    println!(
        "s020f_cpu axis={} cycles={cycles} elapsed_ns={elapsed_ns} throughput_cycles_per_s={throughput}",
        axis.name()
    );
}

fn measure_allocations(axis: Axis) {
    let mut term = axis.terminal();
    warm(axis, &mut term);
    reset_allocations();
    MEASURING.store(true, Ordering::Release);
    for _ in 0..axis.cycles() {
        axis.cycle(&mut term);
    }
    MEASURING.store(false, Ordering::Release);
    let metrics = allocation_metrics();
    println!(
        "s020f_alloc axis={} cycles={} alloc={} alloc_bytes={} alloc_zeroed={} alloc_zeroed_bytes={} realloc={} realloc_bytes={} dealloc={} dealloc_bytes={} requested_bytes={}",
        axis.name(),
        axis.cycles(),
        metrics.alloc,
        metrics.alloc_bytes,
        metrics.alloc_zeroed,
        metrics.alloc_zeroed_bytes,
        metrics.realloc,
        metrics.realloc_bytes,
        metrics.dealloc,
        metrics.dealloc_bytes,
        metrics.alloc_bytes + metrics.alloc_zeroed_bytes + metrics.realloc_bytes,
    );
    if matches!(axis, Axis::SameSize) {
        assert_eq!(
            metrics,
            AllocationMetrics::default(),
            "same-size hot path allocated"
        );
    }
}

fn current_rss_bytes() -> u64 {
    let output = Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("run ps for current RSS");
    assert!(output.status.success(), "ps failed: {output:?}");
    let kib = std::str::from_utf8(&output.stdout)
        .expect("ps RSS is UTF-8")
        .trim()
        .parse::<u64>()
        .expect("ps RSS is numeric KiB");
    kib * 1024
}

fn high_water_rss_bytes() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` points to enough writable storage and success initializes it.
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    // SAFETY: the successful `getrusage` call initialized the complete value.
    let raw = unsafe { usage.assume_init().ru_maxrss };
    let raw = u64::try_from(raw).expect("resident set size is non-negative");
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        raw
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        raw * 1024
    }
}

fn measure_ram(axis: Axis) {
    let mut term = axis.terminal();
    let cold = current_rss_bytes();
    let cold_hwm = high_water_rss_bytes();
    warm(axis, &mut term);
    let steady = current_rss_bytes();
    let steady_hwm = high_water_rss_bytes();
    for _ in 0..axis.ram_cycles() {
        axis.cycle(&mut term);
    }
    black_box(&term);
    let peak = current_rss_bytes();
    let peak_hwm = high_water_rss_bytes();
    println!(
        "s020f_ram axis={} cycles={} cold_rss_bytes={cold} cold_hwm_bytes={cold_hwm} steady_rss_bytes={steady} steady_hwm_bytes={steady_hwm} peak_rss_bytes={peak} peak_hwm_bytes={peak_hwm}",
        axis.name(),
        axis.ram_cycles(),
    );
}

fn scaling_geometry() -> Option<(&'static str, u16, u16, usize)> {
    match std::env::var("S020F_SCALE").ok()?.as_str() {
        "small" => Some(("small", 1, 1, 0)),
        "medium" => Some(("medium", 80, 24, 1_000)),
        "large" => Some(("large", 200, 60, 10_000)),
        value => panic!("unknown S020F_SCALE={value}"),
    }
}

fn terminal_with_history(cols: u16, rows: u16, history: usize) -> Term {
    let mut term = Term::new(cols, rows);
    term.state.screen.set_scrollback_limit(history);
    for _ in 0..history.saturating_add(usize::from(rows)) {
        term.advance(b"x\r\n", 0);
    }
    assert_eq!(term.screen().scrollback_len(), history);
    term
}

fn measure_scaling() {
    let (name, cols, rows, history) =
        scaling_geometry().expect("S020F_SCALE is required for the scaling phase");
    let mut term = terminal_with_history(cols, rows, history);
    for _ in 0..WARM_CYCLES {
        term.resize(cols, rows);
    }
    let same_started = Instant::now();
    for _ in 0..SCALING_SAME_SIZE_CYCLES {
        term.resize(cols, rows);
    }
    let same_ns = same_started.elapsed().as_nanos();
    let other_cols = if cols == 1 { 2 } else { cols - 1 };
    reset_allocations();
    MEASURING.store(true, Ordering::Release);
    let reflow_started = Instant::now();
    term.resize(other_cols, rows);
    term.resize(cols, rows);
    let reflow_ns = reflow_started.elapsed().as_nanos();
    MEASURING.store(false, Ordering::Release);
    let metrics = allocation_metrics();
    println!(
        "s020f_scaling scale={name} cols={cols} rows={rows} history={} same_size_cycles={SCALING_SAME_SIZE_CYCLES} same_size_ns={same_ns} reflow_pair_ns={reflow_ns} alloc={} alloc_bytes={} alloc_zeroed={} alloc_zeroed_bytes={} realloc={} realloc_bytes={} dealloc={} dealloc_bytes={} requested_bytes={}",
        term.screen().scrollback_len(),
        metrics.alloc,
        metrics.alloc_bytes,
        metrics.alloc_zeroed,
        metrics.alloc_zeroed_bytes,
        metrics.realloc,
        metrics.realloc_bytes,
        metrics.dealloc,
        metrics.dealloc_bytes,
        metrics.alloc_bytes + metrics.alloc_zeroed_bytes + metrics.realloc_bytes,
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S020F numerical harness")]
fn cursor_reflow_residual_numerical_harness() {
    assert!(
        !cfg!(debug_assertions),
        "S020F measurements require --release"
    );
    let Some(phase) = std::env::var("S020F_PHASE").ok() else {
        println!("s020f_harness dormant: set S020F_PHASE=cpu|alloc|ram|scaling");
        return;
    };
    match phase.as_str() {
        "scaling" => measure_scaling(),
        "cpu" | "alloc" | "ram" => {
            let axis = Axis::from_env().expect("S020F_AXIS is required for this phase");
            match phase.as_str() {
                "cpu" => measure_cpu(axis),
                "alloc" => measure_allocations(axis),
                "ram" => measure_ram(axis),
                _ => unreachable!(),
            }
        }
        value => panic!("unknown S020F_PHASE={value}"),
    }
}
