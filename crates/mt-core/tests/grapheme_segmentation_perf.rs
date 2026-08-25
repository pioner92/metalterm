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

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        REQUESTED_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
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

fn ascii_sample() -> (f64, u64, u64) {
    const ASCII: &[u8; 512] = &[b'A'; 512];
    const ITERATIONS: usize = 2_000;

    let mut term = Term::new(1024, 2);
    for _ in 0..64 {
        term.advance(b"\r", 0);
        term.advance(ASCII, 0);
    }
    let measurement = measure(|| {
        for _ in 0..ITERATIONS {
            term.advance(black_box(b"\r"), 0);
            term.advance(black_box(ASCII), 0);
        }
        black_box(term.cursor());
    });
    (
        ns_per(measurement.elapsed, ITERATIONS * ASCII.len()),
        measurement.allocations,
        measurement.requested_bytes,
    )
}

fn emoji_combining_sample() -> (f64, u64, u64) {
    const INPUT: &str = "\r👩🏽\u{200d}💻e\u{301}\u{308}🇺🇸";
    const ITERATIONS: usize = 10_000;
    const SCALARS_PER_ITERATION: usize = 9;

    let mut term = Term::new(32, 2);
    term.advance(b"\x1b[?2027h", 0);
    for _ in 0..64 {
        term.advance(INPUT.as_bytes(), 0);
    }
    let measurement = measure(|| {
        for _ in 0..ITERATIONS {
            term.advance(black_box(INPUT.as_bytes()), 0);
        }
        black_box(term.cursor());
    });
    (
        ns_per(measurement.elapsed, ITERATIONS * SCALARS_PER_ITERATION),
        measurement.allocations,
        measurement.requested_bytes,
    )
}

fn transition_sample() -> (f64, u64, u64) {
    const CORPUS: &[char] = &[
        '\r', '\n', '\u{1100}', '\u{1161}', '\u{11a8}', '\u{915}', '\u{94d}', '\u{937}', '👩',
        '\u{301}', '\u{200d}', '💻', '🇺', '🇸', '\u{600}', 'a', '\u{903}',
    ];
    const ITERATIONS: usize = 500_000;

    let mut state = GraphemeState::new();
    for _ in 0..64 {
        for &scalar in CORPUS {
            black_box(state.continues(scalar));
        }
    }
    let measurement = measure(|| {
        for _ in 0..ITERATIONS {
            for &scalar in CORPUS {
                black_box(state.continues(black_box(scalar)));
            }
        }
        black_box(state);
    });
    (
        ns_per(measurement.elapsed, ITERATIONS * CORPUS.len()),
        measurement.allocations,
        measurement.requested_bytes,
    )
}

#[derive(Clone, Copy)]
enum Adversary {
    RegionalIndicators,
    Extend,
    Zwj,
    Indic,
}

impl Adversary {
    fn name(self) -> &'static str {
        match self {
            Self::RegionalIndicators => "ri",
            Self::Extend => "extend",
            Self::Zwj => "zwj",
            Self::Indic => "indic",
        }
    }

    fn input(self, scalar_count: usize) -> String {
        match self {
            Self::RegionalIndicators => (0..scalar_count)
                .map(|index| char::from_u32(0x1f1e6 + (index % 26) as u32).unwrap())
                .collect(),
            Self::Extend => std::iter::once('a')
                .chain(std::iter::repeat_n(
                    '\u{301}',
                    scalar_count.saturating_sub(1),
                ))
                .collect(),
            Self::Zwj => {
                let mut input = String::with_capacity(scalar_count * 4);
                input.push('👩');
                for index in 1..scalar_count {
                    input.push(if index % 3 == 1 {
                        '\u{301}'
                    } else if index % 3 == 2 {
                        '\u{200d}'
                    } else {
                        '💻'
                    });
                }
                input
            }
            Self::Indic => {
                let mut input = String::with_capacity(scalar_count * 3);
                for index in 0..scalar_count {
                    input.push(match index % 3 {
                        0 => '\u{915}',
                        1 => '\u{94d}',
                        _ => '\u{937}',
                    });
                }
                input
            }
        }
    }
}

fn adversarial_sample(kind: Adversary, scalar_count: usize) -> Duration {
    let input = kind.input(scalar_count);
    let mut term = Term::new(16_384, 2);
    term.advance(b"\x1b[?2027h", 0);
    let measurement = measure(|| {
        term.advance(black_box(input.as_bytes()), 0);
        black_box(term.cursor());
    });
    measurement.elapsed
}

#[test]
fn structure_size_contract() {
    assert!(size_of::<SourceCell>() <= 40);
    assert!(size_of::<GraphemeState>() <= 8);
    eprintln!(
        "S062 sizes grapheme_state={} source_cell={} term_state={} term={}",
        size_of::<GraphemeState>(),
        size_of::<SourceCell>(),
        size_of::<TermState>(),
        size_of::<Term>()
    );
}

#[test]
#[ignore = "release-only S062 performance and allocation sample"]
#[allow(clippy::assertions_on_constants)]
fn release_sample() {
    assert!(
        !cfg!(debug_assertions),
        "run the performance sample in release mode"
    );

    let label = std::env::var("MT_GRAPHEME_PERF_LABEL").unwrap_or_else(|_| "sample".into());
    let section = std::env::var("MT_GRAPHEME_PERF_SECTION").unwrap_or_else(|_| "all".into());
    if section != "scale" {
        let (ascii_ns, ascii_allocations, ascii_bytes) = ascii_sample();
        let (emoji_ns, emoji_allocations, emoji_bytes) = emoji_combining_sample();
        let (transition_ns, transition_allocations, transition_bytes) = transition_sample();
        eprintln!(
            "S062 {label} ascii_ns_per_scalar={ascii_ns:.6} ascii_allocations={ascii_allocations} ascii_requested_bytes={ascii_bytes} emoji_ns_per_scalar={emoji_ns:.6} emoji_allocations={emoji_allocations} emoji_requested_bytes={emoji_bytes} transition_ns_per_scalar={transition_ns:.6} transition_allocations={transition_allocations} transition_requested_bytes={transition_bytes}"
        );
        if section == "hot" {
            return;
        }
    }

    for kind in [
        Adversary::RegionalIndicators,
        Adversary::Extend,
        Adversary::Zwj,
        Adversary::Indic,
    ] {
        let small = adversarial_sample(kind, 4_096);
        let large = adversarial_sample(kind, 8_192);
        let ratio = large.as_secs_f64() / small.as_secs_f64();
        eprintln!(
            "S062 {label} adversary={} ns_4096={} ns_8192={} ratio={ratio:.6}",
            kind.name(),
            small.as_nanos(),
            large.as_nanos()
        );
    }
}
