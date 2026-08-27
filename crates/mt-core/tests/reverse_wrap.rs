//! S015 reverse-wrap regressions and immutable numerical harness.
//!
//! The release harness emits one sample per process. Select a phase with
//! `S015_PHASE=cpu|alloc|ram|layout` and an axis with `S015_AXIS`; ordinary test runs
//! leave the numerical work dormant.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::{GridSource, ReflowMap, Reflowed, Screen, SourceCell, Term};

const ASCII_BYTES: usize = 16 * 1024 * 1024;
const ASCII_CHUNK_BYTES: usize = 16 * 1024;
const ASCII_CHUNK: [u8; ASCII_CHUNK_BYTES] = [b'x'; ASCII_CHUNK_BYTES];
const NON_BOUNDARY_OPS: usize = 1_000_000;
const MODE_CYCLES: usize = 100_000;
const CROSSING_OPS: usize = 100_000;
const WARM_OPS: usize = 4_096;

const BS_NON_BOUNDARY_80: &[u8] = b"\x1b[13;2H\x08";
const BS_BOUNDARY_80: &[u8] = b"\x1b[13;1H\x08";
const CUB_NON_BOUNDARY_80: &[u8] = b"\x1b[13;2H\x1b[D";
const CUB_BOUNDARY_80: &[u8] = b"\x1b[13;1H\x1b[D";
const BS_NON_BOUNDARY_200: &[u8] = b"\x1b[31;2H\x08";
const BS_BOUNDARY_200: &[u8] = b"\x1b[31;1H\x08";
const CUB_NON_BOUNDARY_200: &[u8] = b"\x1b[31;2H\x1b[D";
const CUB_BOUNDARY_200: &[u8] = b"\x1b[31;1H\x1b[D";
const CUB_DISTANCE_80_SMALL: &[u8] = b"\x1b[20;1H\x1b[80D";
const CUB_DISTANCE_640_SMALL: &[u8] = b"\x1b[20;1H\x1b[640D";
const CUB_DISTANCE_80_TALL: &[u8] = b"\x1b[30;1H\x1b[80D";
const CUB_DISTANCE_640_TALL: &[u8] = b"\x1b[30;1H\x1b[640D";
const MODE_CYCLE: &[u8] = b"\x1b[?45h\x1b[?45$p\x1b[?45l\x1b[?1045h\x1b[?1045$p\x1b[?1045l";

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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Axis {
    Ascii,
    BsOff,
    CubOff,
    ModeLifecycle,
    BsOn,
    CubOn,
    BsNonBoundary80,
    BsBoundary80,
    CubNonBoundary80,
    CubBoundary80,
    BsNonBoundary200,
    BsBoundary200,
    CubNonBoundary200,
    CubBoundary200,
    CubDistance80Small,
    CubDistance640Small,
    CubDistance80Tall,
    CubDistance640Tall,
}

impl Axis {
    fn from_env() -> Option<Self> {
        match std::env::var("S015_AXIS").ok()?.as_str() {
            "ascii" => Some(Self::Ascii),
            "bs-off" => Some(Self::BsOff),
            "cub-off" => Some(Self::CubOff),
            "mode-lifecycle" => Some(Self::ModeLifecycle),
            "bs-on" => Some(Self::BsOn),
            "cub-on" => Some(Self::CubOn),
            "bs-non-boundary-80" => Some(Self::BsNonBoundary80),
            "bs-boundary-80" => Some(Self::BsBoundary80),
            "cub-non-boundary-80" => Some(Self::CubNonBoundary80),
            "cub-boundary-80" => Some(Self::CubBoundary80),
            "bs-non-boundary-200" => Some(Self::BsNonBoundary200),
            "bs-boundary-200" => Some(Self::BsBoundary200),
            "cub-non-boundary-200" => Some(Self::CubNonBoundary200),
            "cub-boundary-200" => Some(Self::CubBoundary200),
            "cub-distance-80-small" => Some(Self::CubDistance80Small),
            "cub-distance-640-small" => Some(Self::CubDistance640Small),
            "cub-distance-80-tall" => Some(Self::CubDistance80Tall),
            "cub-distance-640-tall" => Some(Self::CubDistance640Tall),
            value => panic!("unknown S015_AXIS={value}"),
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::BsOff => "bs-off",
            Self::CubOff => "cub-off",
            Self::ModeLifecycle => "mode-lifecycle",
            Self::BsOn => "bs-on",
            Self::CubOn => "cub-on",
            Self::BsNonBoundary80 => "bs-non-boundary-80",
            Self::BsBoundary80 => "bs-boundary-80",
            Self::CubNonBoundary80 => "cub-non-boundary-80",
            Self::CubBoundary80 => "cub-boundary-80",
            Self::BsNonBoundary200 => "bs-non-boundary-200",
            Self::BsBoundary200 => "bs-boundary-200",
            Self::CubNonBoundary200 => "cub-non-boundary-200",
            Self::CubBoundary200 => "cub-boundary-200",
            Self::CubDistance80Small => "cub-distance-80-small",
            Self::CubDistance640Small => "cub-distance-640-small",
            Self::CubDistance80Tall => "cub-distance-80-tall",
            Self::CubDistance640Tall => "cub-distance-640-tall",
        }
    }

    const fn operations(self) -> usize {
        match self {
            Self::Ascii => ASCII_BYTES,
            Self::BsOff | Self::CubOff | Self::BsOn | Self::CubOn => NON_BOUNDARY_OPS,
            Self::ModeLifecycle => MODE_CYCLES,
            _ => CROSSING_OPS,
        }
    }

    const fn ram_operations(self) -> usize {
        match self {
            Self::Ascii => ASCII_CHUNK_BYTES * 64,
            Self::ModeLifecycle => 10_000,
            _ => 100_000,
        }
    }

    const fn geometry(self) -> (u16, u16) {
        match self {
            Self::BsNonBoundary200
            | Self::BsBoundary200
            | Self::CubNonBoundary200
            | Self::CubBoundary200
            | Self::CubDistance80Tall
            | Self::CubDistance640Tall => (200, 60),
            _ => (80, 24),
        }
    }

    const fn stream(self) -> Option<&'static [u8]> {
        match self {
            Self::BsOff | Self::BsOn | Self::BsNonBoundary80 => Some(BS_NON_BOUNDARY_80),
            Self::CubOff | Self::CubOn | Self::CubNonBoundary80 => Some(CUB_NON_BOUNDARY_80),
            Self::BsBoundary80 => Some(BS_BOUNDARY_80),
            Self::CubBoundary80 => Some(CUB_BOUNDARY_80),
            Self::BsNonBoundary200 => Some(BS_NON_BOUNDARY_200),
            Self::BsBoundary200 => Some(BS_BOUNDARY_200),
            Self::CubNonBoundary200 => Some(CUB_NON_BOUNDARY_200),
            Self::CubBoundary200 => Some(CUB_BOUNDARY_200),
            Self::CubDistance80Small => Some(CUB_DISTANCE_80_SMALL),
            Self::CubDistance640Small => Some(CUB_DISTANCE_640_SMALL),
            Self::CubDistance80Tall => Some(CUB_DISTANCE_80_TALL),
            Self::CubDistance640Tall => Some(CUB_DISTANCE_640_TALL),
            Self::Ascii | Self::ModeLifecycle => None,
        }
    }

    const fn needs_wrapped_rows(self) -> bool {
        matches!(
            self,
            Self::BsNonBoundary80
                | Self::BsBoundary80
                | Self::CubNonBoundary80
                | Self::CubBoundary80
                | Self::BsNonBoundary200
                | Self::BsBoundary200
                | Self::CubNonBoundary200
                | Self::CubBoundary200
                | Self::CubDistance80Small
                | Self::CubDistance640Small
                | Self::CubDistance80Tall
                | Self::CubDistance640Tall
        )
    }
}

fn query(term: &mut Term, mode: u16) -> Vec<u8> {
    term.state.reply.clear();
    term.advance(format!("\x1b[?{mode}$p").as_bytes(), 0);
    term.state.reply.clone()
}

fn row_text(term: &Term, row: u16) -> String {
    (0..term.cols())
        .map(|column| term.cell(column, row).map_or(' ', |cell| cell.ch))
        .collect()
}

#[test]
fn reverse_wrap_modes_have_the_exact_owned_lifecycle() {
    let mut term = Term::new(5, 3);
    assert_eq!(query(&mut term, 45), b"\x1b[?45;2$y");
    assert_eq!(query(&mut term, 1045), b"\x1b[?1045;2$y");
    term.advance(b"\x1b[?45;1045h", 0);
    assert_eq!(query(&mut term, 45), b"\x1b[?45;1$y");
    assert_eq!(query(&mut term, 1045), b"\x1b[?1045;1$y");
    term.advance(b"\x1b[!p", 0);
    assert_eq!(query(&mut term, 45), b"\x1b[?45;2$y");
    assert_eq!(
        query(&mut term, 1045),
        b"\x1b[?1045;1$y",
        "pinned Ghostty preserves extended reverse wrap through DECSTR"
    );
    term.advance(b"\x1b[?45;1045h\x1bc", 0);
    assert_eq!(query(&mut term, 45), b"\x1b[?45;2$y");
    assert_eq!(query(&mut term, 1045), b"\x1b[?1045;2$y");
}

#[test]
fn bs_and_cub_reverse_only_across_the_allowed_rows() {
    let mut term = Term::new(5, 5);
    term.advance(b"\x1b[?45hABCDE1\x1b[2;1H\x08", 0);
    assert_eq!(term.cursor(), (4, 0));
    assert!(term.screen().is_wrapped(0));
    assert_eq!(row_text(&term, 0), "ABCDE");

    term.advance(b"\x1bc\x1b[?45hABCDE\r\n1\x1b[2;1H\x1b[D", 0);
    assert_eq!(term.cursor(), (0, 1), "mode 45 crossed an unwrapped row");

    term.advance(b"\x1b[?1045h\x1b[D", 0);
    assert_eq!(term.cursor(), (4, 0), "mode 1045 did not cross it");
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

fn terminal(axis: Axis) -> Term {
    let (cols, rows) = axis.geometry();
    let mut term = Term::new(cols, rows);
    term.set_history_limit(0);
    if matches!(axis, Axis::BsOn | Axis::CubOn) {
        term.advance(b"\x1b[?45;1045h", 0);
    }
    if axis.needs_wrapped_rows() {
        term.advance(b"\x1b[?45h\x1b[?1045l", 0);
        let fill = vec![b'x'; usize::from(cols) * usize::from(rows.saturating_sub(1)) + 1];
        term.begin_batch();
        term.advance(&fill, 0);
        term.finish_batch();
        for row in 0..rows.saturating_sub(1) {
            assert!(
                term.screen().is_wrapped(row),
                "setup row {row} is not wrapped"
            );
        }
    }
    term
}

fn run_ascii(term: &mut Term, bytes: usize) {
    assert!(bytes.is_multiple_of(ASCII_CHUNK_BYTES));
    for _ in 0..bytes / ASCII_CHUNK_BYTES {
        term.begin_batch();
        term.advance(black_box(&ASCII_CHUNK), 0);
        term.finish_batch();
    }
}

fn run_axis(axis: Axis, term: &mut Term, operations: usize) {
    match axis {
        Axis::Ascii => run_ascii(term, operations),
        Axis::ModeLifecycle => {
            for _ in 0..operations {
                term.advance(black_box(MODE_CYCLE), 0);
                term.state.reply.clear();
            }
        }
        _ => {
            let stream = axis.stream().expect("byte-stream axis");
            for _ in 0..operations {
                term.advance(black_box(stream), 0);
            }
        }
    }
    black_box(term.cursor());
    black_box(term.state.wrap_pending());
}

fn warm(axis: Axis, term: &mut Term) {
    let operations = match axis {
        Axis::Ascii => ASCII_CHUNK_BYTES * 64,
        Axis::ModeLifecycle => 2_048,
        _ => WARM_OPS,
    };
    run_axis(axis, term, operations);
}

fn measure_cpu(axis: Axis) {
    let mut term = terminal(axis);
    warm(axis, &mut term);
    let operations = axis.operations();
    let started = Instant::now();
    run_axis(axis, &mut term, operations);
    let elapsed_ns = started.elapsed().as_nanos();
    let throughput = (operations as u128 * 1_000_000_000) / elapsed_ns;
    println!(
        "s015_cpu axis={} operations={operations} elapsed_ns={elapsed_ns} throughput_per_s={throughput}",
        axis.name()
    );
}

fn measure_allocations(axis: Axis) {
    let mut term = terminal(axis);
    warm(axis, &mut term);
    reset_allocations();
    MEASURING.store(true, Ordering::Release);
    run_axis(axis, &mut term, axis.operations());
    MEASURING.store(false, Ordering::Release);
    let metrics = allocation_metrics();
    let requested = metrics.alloc_bytes + metrics.alloc_zeroed_bytes + metrics.realloc_bytes;
    println!(
        "s015_alloc axis={} operations={} alloc={} alloc_bytes={} alloc_zeroed={} alloc_zeroed_bytes={} realloc={} realloc_bytes={} dealloc={} dealloc_bytes={} requested_bytes={requested}",
        axis.name(),
        axis.operations(),
        metrics.alloc,
        metrics.alloc_bytes,
        metrics.alloc_zeroed,
        metrics.alloc_zeroed_bytes,
        metrics.realloc,
        metrics.realloc_bytes,
        metrics.dealloc,
        metrics.dealloc_bytes,
    );
    assert_eq!(metrics.alloc, 0, "{} allocated", axis.name());
    assert_eq!(metrics.alloc_zeroed, 0, "{} allocated zeroed", axis.name());
    assert_eq!(metrics.realloc, 0, "{} reallocated", axis.name());
    assert_eq!(requested, 0, "{} requested bytes", axis.name());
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
    let mut term = terminal(axis);
    let cold = current_rss_bytes();
    let cold_hwm = high_water_rss_bytes();
    warm(axis, &mut term);
    let steady = current_rss_bytes();
    let steady_hwm = high_water_rss_bytes();
    run_axis(axis, &mut term, axis.ram_operations());
    black_box(&term);
    let peak = current_rss_bytes();
    let peak_hwm = high_water_rss_bytes();
    println!(
        "s015_ram axis={} operations={} cold_rss_bytes={cold} cold_hwm_bytes={cold_hwm} steady_rss_bytes={steady} steady_hwm_bytes={steady_hwm} peak_rss_bytes={peak} peak_hwm_bytes={peak_hwm}",
        axis.name(),
        axis.ram_operations(),
    );
}

fn measure_layouts() {
    use std::mem::size_of;

    println!("s015_layout SourceCell={}", size_of::<SourceCell>());
    println!("s015_layout Screen={}", size_of::<Screen>());
    println!(
        "s015_layout TermState={}",
        size_of::<mt_core::term::TermState>()
    );
    println!("s015_layout Term={}", size_of::<Term>());
    println!("s015_layout ReflowMap={}", size_of::<ReflowMap>());
    println!(
        "s015_layout Settle={}",
        size_of::<mt_core::screen::Settle>()
    );
    println!("s015_layout Reflowed={}", size_of::<Reflowed>());
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S015 numerical harness")]
fn reverse_wrap_numerical_harness() {
    assert!(
        !cfg!(debug_assertions),
        "S015 measurements require --release"
    );
    let Some(phase) = std::env::var("S015_PHASE").ok() else {
        println!("s015_harness dormant: set S015_PHASE=cpu|alloc|ram|layout");
        return;
    };
    match phase.as_str() {
        "layout" => measure_layouts(),
        "cpu" | "alloc" | "ram" => {
            let axis = Axis::from_env().expect("S015_AXIS is required for this phase");
            match phase.as_str() {
                "cpu" => measure_cpu(axis),
                "alloc" => measure_allocations(axis),
                "ram" => measure_ram(axis),
                _ => unreachable!(),
            }
        }
        value => panic!("unknown S015_PHASE={value}"),
    }
}
