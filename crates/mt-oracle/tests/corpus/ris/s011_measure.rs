//! Standalone S011 numerical harness.
//!
//! Compile this exact source against one resolved `mt-core` rlib. One process emits one
//! retained sample; `s011_measure.py` owns the immutable B/F order and count contract.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::{ClusterTable, LinkTable, ObjectTable, Screen, SourceCell, Term, Theme};

const COLS: u16 = 80;
const ROWS: u16 = 24;
const FIXED_HISTORY: usize = 4_096;
const SCALE_SMALL_HISTORY: usize = 1_024;
const SCALE_LARGE_HISTORY: usize = 10_240;
const DIRTY_SCREEN: [u8; COLS as usize * ROWS as usize] = [b'X'; COLS as usize * ROWS as usize];
const ASCII: &[u8] = b"\rMetalTerm ASCII hot path: git status --short; cargo test -p mt-core";
const UNICODE: &[u8] =
    "\rCafe\u{301} 👨\u{200d}👩\u{200d}👧\u{200d}👦 ⚙️ Καλημέρα 日本語".as_bytes();
const CONTROL_QUERY: &[u8] = b"\x1b[?25l\x1b[?25$p\x1b[5n\x1b[?25h\x1b[?2027$p";
const REPEATABLE_DIRTY_STATE: &[u8] = concat!(
    "\x1b[4h\x1b[20h\x1b[?1h\x1b[?6h\x1b[?7l\x1b[?25l",
    "\x1b[?1000h\x1b[?1004h\x1b[?2004h\x1b[?2026h\x1b=",
    "\x1b[2;23r\x1b[3g\x1b(0\x0e",
    "\x1b]0;s011-dirty-title\x07",
    "\x1b]7;file://localhost/tmp/s011-dirty\x1b\\",
    "\x1b]8;id=s011;https://example.test/s011\x1b\\L",
    "\x07\x1b]9;s011 dirty notification\x07",
    "\x1b]52;c;SGVsbG8=\x07\x1b[6n",
)
.as_bytes();
const ONE_SHOT_DIRTY_STATE: &[u8] = concat!(
    "\x1b[22;0t",
    "\x1b]133;A\x07$ \x1b]133;B\x07echo\r\n\x1b]133;C\x07out",
    "\x1b]4;1;#112233\x1b\\",
    "\x1b]10;#224466\x1b\\\x1b]11;#335577\x1b\\\x1b]12;#446688\x1b\\",
)
.as_bytes();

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
        // SAFETY: the request is forwarded unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            ALLOC_ZEROED_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_ZEROED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: the request is forwarded unchanged to the system allocator.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if MEASURING.load(Ordering::Relaxed) {
            REALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            REALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        }
        // SAFETY: the request is forwarded unchanged to the system allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if MEASURING.load(Ordering::Relaxed) {
            DEALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            DEALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        // SAFETY: `ptr` and `layout` came from the paired allocation call.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy, Debug)]
enum Axis {
    Ascii,
    Unicode,
    ControlQuery,
    ProductRis,
    StrictRis,
}

impl Axis {
    fn from_env() -> Self {
        match required("S011_AXIS").as_str() {
            "ascii" => Self::Ascii,
            "unicode" => Self::Unicode,
            "control-query" => Self::ControlQuery,
            "product-ris" => Self::ProductRis,
            "strict-ris" => Self::StrictRis,
            value => panic!("unknown S011_AXIS={value}"),
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::Unicode => "unicode",
            Self::ControlQuery => "control-query",
            Self::ProductRis => "product-ris",
            Self::StrictRis => "strict-ris",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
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

impl AllocationMetrics {
    const fn requested_bytes(self) -> usize {
        self.alloc_bytes + self.alloc_zeroed_bytes + self.realloc_bytes
    }
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"))
}

fn count(name: &str) -> usize {
    let value = required(name)
        .parse()
        .unwrap_or_else(|_| panic!("{name} must be a positive integer"));
    assert!(value > 0, "{name} must be positive");
    value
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

fn terminal(product: bool, history: usize) -> Term {
    let mut term = Term::new(COLS, ROWS);
    if product {
        term.apply_metalterm_profile();
    }
    term.state.screen.set_scrollback_limit(history);
    for _ in 0..history.saturating_add(usize::from(ROWS)) {
        term.advance(b"history\r\n", 0);
    }
    assert_eq!(term.state.screen.scrollback_len(), history);
    term.advance(
        b"\x1b]4;1;#112233\x1b\\\x1b]10;#224466\x1b\\\x1b]11;#335577\x1b\\\x1b]12;#446688\x1b\\",
        0,
    );
    term
}

fn dirtify(term: &mut Term, one_shot: bool) {
    term.state.reply.clear();
    term.advance(b"\x1b[H", 0);
    term.advance(&DIRTY_SCREEN, 0);
    term.advance(REPEATABLE_DIRTY_STATE, 0);
    if one_shot {
        term.advance(ONE_SHOT_DIRTY_STATE, 0);
    }
}

fn hot_terminal() -> Term {
    let mut term = Term::new(COLS, ROWS);
    term.apply_metalterm_profile();
    term
}

#[inline(never)]
fn hot_cycle(axis: Axis, term: &mut Term) {
    match axis {
        Axis::Ascii => term.advance(black_box(ASCII), 0),
        Axis::Unicode => term.advance(black_box(UNICODE), 0),
        Axis::ControlQuery => {
            term.state.reply.clear();
            term.advance(black_box(CONTROL_QUERY), 0);
            black_box(term.state.reply.len());
        }
        Axis::ProductRis | Axis::StrictRis => unreachable!(),
    }
    black_box(term.cursor());
}

fn warm_hot(axis: Axis, term: &mut Term, warm: usize) {
    for _ in 0..warm {
        hot_cycle(axis, term);
    }
}

fn timed_product_ris(iterations: usize, warm: usize, history: usize) -> u128 {
    let mut term = terminal(true, history);
    for _ in 0..warm {
        dirtify(&mut term, false);
        term.advance(b"\x1bc", 0);
    }
    let mut elapsed_ns = 0;
    for _ in 0..iterations {
        dirtify(&mut term, false);
        let started = Instant::now();
        term.advance(black_box(b"\x1bc"), 0);
        elapsed_ns += started.elapsed().as_nanos();
    }
    black_box(term);
    elapsed_ns
}

fn timed_strict_ris(iterations: usize, warm: usize, history: usize) -> u128 {
    for _ in 0..warm {
        let mut term = terminal(false, history);
        dirtify(&mut term, true);
        term.advance(b"\x1bc", 0);
    }
    let mut elapsed_ns = 0;
    for _ in 0..iterations {
        let mut term = terminal(false, history);
        dirtify(&mut term, true);
        let started = Instant::now();
        term.advance(black_box(b"\x1bc"), 0);
        elapsed_ns += started.elapsed().as_nanos();
        black_box(term);
    }
    elapsed_ns
}

fn measure_cpu(axis: Axis) {
    let iterations = count("S011_ITERS");
    let warm = count("S011_WARM_ITERS");
    let elapsed_ns = match axis {
        Axis::Ascii | Axis::Unicode | Axis::ControlQuery => {
            let mut term = hot_terminal();
            warm_hot(axis, &mut term, warm);
            let started = Instant::now();
            for _ in 0..iterations {
                hot_cycle(axis, &mut term);
            }
            let elapsed = started.elapsed().as_nanos();
            black_box(term);
            elapsed
        }
        Axis::ProductRis => timed_product_ris(iterations, warm, FIXED_HISTORY),
        Axis::StrictRis => timed_strict_ris(iterations, warm, FIXED_HISTORY),
    };
    println!(
        "s011_cpu axis={} iterations={iterations} warm={warm} history={FIXED_HISTORY} elapsed_ns={elapsed_ns}",
        axis.name()
    );
}

fn measure_allocations(axis: Axis) {
    let iterations = count("S011_ITERS");
    let warm = count("S011_WARM_ITERS");
    let mut term = match axis {
        Axis::Ascii | Axis::Unicode | Axis::ControlQuery => {
            let mut term = hot_terminal();
            warm_hot(axis, &mut term, warm);
            term
        }
        Axis::ProductRis => {
            let mut warm_term = terminal(true, FIXED_HISTORY);
            dirtify(&mut warm_term, true);
            warm_term.advance(b"\x1bc", 0);
            let mut term = terminal(true, FIXED_HISTORY);
            dirtify(&mut term, true);
            term
        }
        Axis::StrictRis => {
            let mut warm_term = terminal(false, FIXED_HISTORY);
            dirtify(&mut warm_term, true);
            warm_term.advance(b"\x1bc", 0);
            let mut term = terminal(false, FIXED_HISTORY);
            dirtify(&mut term, true);
            term
        }
    };

    reset_allocations();
    MEASURING.store(true, Ordering::Release);
    match axis {
        Axis::Ascii | Axis::Unicode | Axis::ControlQuery => {
            for _ in 0..iterations {
                hot_cycle(axis, &mut term);
            }
        }
        Axis::ProductRis | Axis::StrictRis => term.advance(black_box(b"\x1bc"), 0),
    }
    MEASURING.store(false, Ordering::Release);
    let metrics = allocation_metrics();
    println!(
        "s011_alloc axis={} iterations={iterations} alloc={} alloc_bytes={} alloc_zeroed={} alloc_zeroed_bytes={} realloc={} realloc_bytes={} dealloc={} dealloc_bytes={} requested_bytes={}",
        axis.name(),
        metrics.alloc,
        metrics.alloc_bytes,
        metrics.alloc_zeroed,
        metrics.alloc_zeroed_bytes,
        metrics.realloc,
        metrics.realloc_bytes,
        metrics.dealloc,
        metrics.dealloc_bytes,
        metrics.requested_bytes(),
    );
    black_box(term);
}

fn current_rss_bytes() -> u64 {
    let output = Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("run ps for current RSS");
    assert!(output.status.success(), "ps failed: {output:?}");
    std::str::from_utf8(&output.stdout)
        .expect("ps RSS is UTF-8")
        .trim()
        .parse::<u64>()
        .expect("ps RSS is numeric KiB")
        * 1024
}

fn measure_ram(axis: Axis) {
    assert!(matches!(axis, Axis::ProductRis | Axis::StrictRis));
    let iterations = count("S011_ITERS");
    let cold_rss_bytes = current_rss_bytes();
    let product = matches!(axis, Axis::ProductRis);
    let mut term = terminal(product, FIXED_HISTORY);
    dirtify(&mut term, true);
    let steady_rss_bytes = current_rss_bytes();
    let checkpoint = (iterations / 10).max(1);
    for n in 0..iterations {
        term.advance(b"\x1bc", 0);
        if product {
            dirtify(&mut term, false);
        }
        if n + 1 == checkpoint {
            let checkpoint_rss_bytes = current_rss_bytes();
            println!(
                "s011_ram_checkpoint axis={} iterations={} rss_bytes={checkpoint_rss_bytes}",
                axis.name(),
                n + 1
            );
        }
    }
    black_box(&term);
    let final_rss_bytes = current_rss_bytes();
    println!(
        "s011_ram axis={} iterations={iterations} history={FIXED_HISTORY} cold_rss_bytes={cold_rss_bytes} steady_rss_bytes={steady_rss_bytes} final_rss_bytes={final_rss_bytes}",
        axis.name()
    );
}

fn measure_scaling(axis: Axis) {
    assert!(matches!(axis, Axis::ProductRis | Axis::StrictRis));
    let iterations = count("S011_ITERS");
    let warm = count("S011_WARM_ITERS");
    let (scale, history) = match required("S011_SCALE").as_str() {
        "small" => ("small", SCALE_SMALL_HISTORY),
        "large" => ("large", SCALE_LARGE_HISTORY),
        value => panic!("unknown S011_SCALE={value}"),
    };
    let elapsed_ns = if matches!(axis, Axis::ProductRis) {
        timed_product_ris(iterations, warm, history)
    } else {
        timed_strict_ris(iterations, warm, history)
    };
    println!(
        "s011_scaling axis={} scale={scale} history={history} iterations={iterations} warm={warm} elapsed_ns={elapsed_ns}",
        axis.name()
    );
}

fn measure_layouts() {
    println!(
        "s011_layout SourceCell={} Screen={} TermState={} Term={} ObjectTable={} LinkTable={} ClusterTable={} SemanticTracker={} Theme={}",
        std::mem::size_of::<SourceCell>(),
        std::mem::size_of::<Screen>(),
        std::mem::size_of::<mt_core::term::TermState>(),
        std::mem::size_of::<Term>(),
        std::mem::size_of::<ObjectTable>(),
        std::mem::size_of::<LinkTable>(),
        std::mem::size_of::<ClusterTable>(),
        std::mem::size_of::<mt_core::semantic::SemanticTracker>(),
        std::mem::size_of::<Theme>(),
    );
}

fn main() {
    match required("S011_PHASE").as_str() {
        "cpu" => measure_cpu(Axis::from_env()),
        "alloc" => measure_allocations(Axis::from_env()),
        "ram" => measure_ram(Axis::from_env()),
        "scaling" => measure_scaling(Axis::from_env()),
        "layout" => measure_layouts(),
        value => panic!("unknown S011_PHASE={value}"),
    }
}
