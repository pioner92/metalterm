use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mt_core::{GridSource, SearchPoint, Term};
use mt_gpu::detect::{LinkScratch, url_span_at};
use mt_gpu::search::{LineSource, Scan, SearchOptions};

struct CountingAllocator;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn term(line: &str) -> Term {
    let mut term = Term::new(80, 48);
    for row in 0..48 {
        term.advance(line.as_bytes(), 0);
        if row != 47 {
            term.advance(b"\r\n", 0);
        }
    }
    term
}

fn term_after_erased_marks(line: &str) -> Term {
    let mut term = Term::new(80, 48);
    term.advance("e\u{301}".as_bytes(), 0);
    term.advance(b"\x1b[2J\x1b[H", 0);
    for row in 0..48 {
        term.advance(line.as_bytes(), 0);
        if row != 47 {
            term.advance(b"\r\n", 0);
        }
    }
    term
}

fn term_after_erased_clusters(line: &str) -> Term {
    let mut term = Term::new(80, 48);
    term.advance(b"\x1b[?2027h", 0);
    term.advance("👨\u{200d}👩".as_bytes(), 0);
    term.advance(b"\x1b[2J\x1b[H", 0);
    for row in 0..48 {
        term.advance(line.as_bytes(), 0);
        if row != 47 {
            term.advance(b"\r\n", 0);
        }
    }
    term
}

fn live_start(term: &Term) -> u64 {
    term.line_range()
        .end
        .saturating_sub(u64::from(GridSource::rows(term)))
}

struct Legacy<'a>(&'a Term);

impl LineSource for Legacy<'_> {
    fn cols(&self) -> u16 {
        GridSource::cols(self.0)
    }

    fn lines(&self) -> Range<u64> {
        self.0.line_range()
    }

    fn live_start(&self) -> u64 {
        live_start(self.0)
    }

    fn alternate(&self) -> bool {
        false
    }

    fn line_wrapped(&self, line: u64) -> Option<bool> {
        Some(self.0.absolute_line(line)?.wrapped())
    }

    fn read_line(
        &self,
        line: u64,
        _linear_base: usize,
        _logical: bool,
        char_limit: usize,
        out: &mut Vec<char>,
        _points: &mut Vec<SearchPoint>,
    ) -> Option<bool> {
        let line = self.0.absolute_line(line)?;
        let count = usize::from(self.cols()).min(char_limit.saturating_sub(out.len())) as u16;
        line.write_chars(0, count, out);
        Some(line.wrapped())
    }
}

struct Unicode<'a>(&'a Term);

impl LineSource for Unicode<'_> {
    fn cols(&self) -> u16 {
        GridSource::cols(self.0)
    }

    fn lines(&self) -> Range<u64> {
        self.0.line_range()
    }

    fn live_start(&self) -> u64 {
        live_start(self.0)
    }

    fn alternate(&self) -> bool {
        false
    }

    fn line_wrapped(&self, line: u64) -> Option<bool> {
        Some(self.0.absolute_line(line)?.wrapped())
    }

    fn read_line(
        &self,
        line: u64,
        linear_base: usize,
        logical: bool,
        char_limit: usize,
        out: &mut Vec<char>,
        points: &mut Vec<SearchPoint>,
    ) -> Option<bool> {
        let line = self.0.absolute_search_line(line)?;
        if !logical && points.is_empty() && !line.has_search_extensions() {
            let count = usize::from(self.cols()).min(char_limit.saturating_sub(out.len())) as u16;
            line.write_chars(0, count, out);
        } else {
            line.write_search_line(self.cols(), linear_base, true, char_limit, out, points);
        }
        Some(line.wrapped())
    }
}

struct CyclingUnicode<'a> {
    source: Unicode<'a>,
    alternate: Cell<bool>,
}

impl CyclingUnicode<'_> {
    fn flip(&self) {
        self.alternate.set(!self.alternate.get());
    }
}

impl LineSource for CyclingUnicode<'_> {
    fn cols(&self) -> u16 {
        self.source.cols()
    }

    fn lines(&self) -> Range<u64> {
        self.source.lines()
    }

    fn live_start(&self) -> u64 {
        self.source.live_start()
    }

    fn alternate(&self) -> bool {
        self.alternate.get()
    }

    fn line_wrapped(&self, line: u64) -> Option<bool> {
        self.source.line_wrapped(line)
    }

    fn read_line(
        &self,
        line: u64,
        linear_base: usize,
        logical: bool,
        char_limit: usize,
        out: &mut Vec<char>,
        points: &mut Vec<SearchPoint>,
    ) -> Option<bool> {
        self.source
            .read_line(line, linear_base, logical, char_limit, out, points)
    }
}

fn sample(src: &dyn LineSource, query: &str, iterations: usize) -> (Duration, u64, usize) {
    let mut scan = Scan::new(query, SearchOptions::default());
    for _ in 0..16 {
        scan.refresh_live(src);
    }
    let hits = scan.total();
    ALLOCATIONS.store(0, Ordering::Relaxed);
    COUNTING.store(true, Ordering::Relaxed);
    let started = Instant::now();
    for _ in 0..iterations {
        scan.refresh_live(black_box(src));
        black_box(scan.total());
    }
    let elapsed = started.elapsed();
    COUNTING.store(false, Ordering::Relaxed);
    (elapsed, ALLOCATIONS.load(Ordering::Relaxed), hits)
}

fn sample_history(
    src: &CyclingUnicode<'_>,
    query: &str,
    iterations: usize,
) -> (Duration, u64, usize) {
    let mut scan = Scan::new(query, SearchOptions::default());
    for _ in 0..16 {
        src.flip();
        scan.sweep(src, usize::MAX);
    }
    let hits = scan.total();
    ALLOCATIONS.store(0, Ordering::Relaxed);
    COUNTING.store(true, Ordering::Relaxed);
    let started = Instant::now();
    for _ in 0..iterations {
        src.flip();
        scan.sweep(black_box(src), usize::MAX);
        black_box(scan.total());
    }
    let elapsed = started.elapsed();
    COUNTING.store(false, Ordering::Relaxed);
    (elapsed, ALLOCATIONS.load(Ordering::Relaxed), hits)
}

struct Samples {
    min: Duration,
    median: Duration,
    max: Duration,
    allocations: u64,
    hits: usize,
}

fn summarize(mut elapsed: [Duration; 6], allocations: u64, hits: Option<usize>) -> Samples {
    elapsed.sort_unstable();
    Samples {
        min: elapsed[0],
        median: (elapsed[2] + elapsed[3]) / 2,
        max: elapsed[5],
        allocations,
        hits: hits.unwrap_or(0),
    }
}

fn record(
    slot: &mut Duration,
    allocations: &mut u64,
    hits: &mut Option<usize>,
    measured: (Duration, u64, usize),
) {
    let (elapsed, calls, found) = measured;
    *slot = elapsed;
    *allocations = (*allocations).max(calls);
    assert!(hits.is_none_or(|expected| expected == found));
    *hits = Some(found);
}

/// Interleaves both readers and reverses their order every round so thermal drift or a
/// short-lived foreground load cannot systematically favour either side.
fn measure_pair(
    baseline: &dyn LineSource,
    candidate: &dyn LineSource,
    query: &str,
    iterations: usize,
) -> (Samples, Samples) {
    let mut baseline_elapsed = [Duration::ZERO; 6];
    let mut candidate_elapsed = [Duration::ZERO; 6];
    let (mut baseline_allocations, mut candidate_allocations) = (0, 0);
    let (mut baseline_hits, mut candidate_hits) = (None, None);
    for round in 0..6 {
        if round % 2 == 0 {
            record(
                &mut baseline_elapsed[round],
                &mut baseline_allocations,
                &mut baseline_hits,
                sample(baseline, query, iterations),
            );
            record(
                &mut candidate_elapsed[round],
                &mut candidate_allocations,
                &mut candidate_hits,
                sample(candidate, query, iterations),
            );
        } else {
            record(
                &mut candidate_elapsed[round],
                &mut candidate_allocations,
                &mut candidate_hits,
                sample(candidate, query, iterations),
            );
            record(
                &mut baseline_elapsed[round],
                &mut baseline_allocations,
                &mut baseline_hits,
                sample(baseline, query, iterations),
            );
        }
    }
    (
        summarize(baseline_elapsed, baseline_allocations, baseline_hits),
        summarize(candidate_elapsed, candidate_allocations, candidate_hits),
    )
}

fn require_release() {
    #[cfg(debug_assertions)]
    panic!("run this benchmark with --release");
}

/// Focused contract for the hot part of Command-hover. Target-string ownership belongs
/// to the rare click path; rebuilding under a stationary pointer must reuse both logical
/// line buffers and make no allocator calls after warm-up.
#[test]
#[ignore = "manual release-mode wrapped-link hover latency and allocation harness"]
fn wrapped_link_hover_reuses_scratch_without_allocating() {
    require_release();
    const ITERATIONS: usize = 100_000;
    let mut term = Term::new(24, 8);
    term.advance(
        b"https://example.dev/a/long/wrapped/link/for/the/hover/hot/path",
        0,
    );
    let source = Unicode(&term);
    let line = term.line_at_row(1);
    let mut scratch = LinkScratch::default();
    for _ in 0..32 {
        assert!(url_span_at(&source, line, 3, &mut scratch).is_some());
    }

    let mut elapsed = [Duration::ZERO; 6];
    let mut allocation_max = 0;
    for sample in &mut elapsed {
        ALLOCATIONS.store(0, Ordering::Relaxed);
        COUNTING.store(true, Ordering::Relaxed);
        let started = Instant::now();
        for _ in 0..ITERATIONS {
            black_box(url_span_at(
                black_box(&source),
                black_box(line),
                black_box(3),
                black_box(&mut scratch),
            ));
        }
        *sample = started.elapsed();
        COUNTING.store(false, Ordering::Relaxed);
        allocation_max = allocation_max.max(ALLOCATIONS.load(Ordering::Relaxed));
    }
    elapsed.sort_unstable();
    let median = (elapsed[2] + elapsed[3]) / 2;
    let ns_per_hover = median.as_nanos() as f64 / ITERATIONS as f64;
    println!("wrapped-link-hover ns_per_hover={ns_per_hover:.3} allocations={allocation_max}");
    assert_eq!(
        allocation_max, 0,
        "warmed stationary wrapped-link hover allocated"
    );
}

#[test]
#[ignore = "manual release-mode Unicode search throughput and allocation harness"]
fn unicode_search_throughput_and_allocations() {
    require_release();
    const ITERATIONS: usize = 10_000;
    const ROWS: f64 = 48.0;

    let ascii = term("prefix alpha suffix");
    let reused_ascii = term_after_erased_marks("prefix alpha suffix");
    let reused_cluster_ascii = term_after_erased_clusters("prefix alpha suffix");
    let cjk = term("prefix 你好 suffix");
    let mut cjk_history = Term::new(80, 48);
    for row in 0..96 {
        cjk_history.advance("prefix 你好 suffix".as_bytes(), 0);
        if row != 95 {
            cjk_history.advance(b"\r\n", 0);
        }
    }
    let (ascii_grid, ascii_logical) =
        measure_pair(&Legacy(&ascii), &Unicode(&ascii), "alpha", ITERATIONS);
    let (reused_ascii_grid, reused_ascii_logical) = measure_pair(
        &Legacy(&reused_ascii),
        &Unicode(&reused_ascii),
        "alpha",
        ITERATIONS,
    );
    let (reused_cluster_grid, reused_cluster_logical) = measure_pair(
        &Legacy(&reused_cluster_ascii),
        &Unicode(&reused_cluster_ascii),
        "alpha",
        ITERATIONS,
    );
    // Keep the exact same query. The grid reader's miss is the bug this change fixes; a
    // substituted placeholder-bearing query would no longer be the same workload.
    let (cjk_grid, cjk_logical) = measure_pair(&Legacy(&cjk), &Unicode(&cjk), "你好", ITERATIONS);
    let history = CyclingUnicode {
        source: Unicode(&cjk_history),
        alternate: Cell::new(false),
    };
    let mut history_elapsed = [Duration::ZERO; 6];
    let mut history_allocations = 0;
    let mut history_hits = None;
    for elapsed in &mut history_elapsed {
        record(
            elapsed,
            &mut history_allocations,
            &mut history_hits,
            sample_history(&history, "你好", ITERATIONS),
        );
    }
    let history_logical = summarize(history_elapsed, history_allocations, history_hits);

    let ns = |elapsed: Duration| elapsed.as_nanos() as f64 / (ITERATIONS as f64 * ROWS);
    println!(
        "unicode-search reader_microbench_ns_per_row \
         ascii_grid[min={:.3},p50={:.3},max={:.3}] \
         ascii_logical[min={:.3},p50={:.3},max={:.3}] \
         reused_ascii_grid[min={:.3},p50={:.3},max={:.3}] \
         reused_ascii_logical[min={:.3},p50={:.3},max={:.3}] \
         reused_cluster_grid[min={:.3},p50={:.3},max={:.3}] \
         reused_cluster_logical[min={:.3},p50={:.3},max={:.3}] \
         cjk_grid[min={:.3},p50={:.3},max={:.3}] \
         cjk_logical[min={:.3},p50={:.3},max={:.3}] \
         history_logical[min={:.3},p50={:.3},max={:.3}]",
        ns(ascii_grid.min),
        ns(ascii_grid.median),
        ns(ascii_grid.max),
        ns(ascii_logical.min),
        ns(ascii_logical.median),
        ns(ascii_logical.max),
        ns(reused_ascii_grid.min),
        ns(reused_ascii_grid.median),
        ns(reused_ascii_grid.max),
        ns(reused_ascii_logical.min),
        ns(reused_ascii_logical.median),
        ns(reused_ascii_logical.max),
        ns(reused_cluster_grid.min),
        ns(reused_cluster_grid.median),
        ns(reused_cluster_grid.max),
        ns(reused_cluster_logical.min),
        ns(reused_cluster_logical.median),
        ns(reused_cluster_logical.max),
        ns(cjk_grid.min),
        ns(cjk_grid.median),
        ns(cjk_grid.max),
        ns(cjk_logical.min),
        ns(cjk_logical.median),
        ns(cjk_logical.max),
        ns(history_logical.min),
        ns(history_logical.median),
        ns(history_logical.max),
    );
    assert_eq!(ascii_grid.hits, ascii_logical.hits);
    assert_eq!(reused_ascii_grid.hits, reused_ascii_logical.hits);
    assert_eq!(
        cjk_grid.hits, 0,
        "grid reader unexpectedly found logical CJK"
    );
    assert_eq!(cjk_logical.hits, 48);
    assert_eq!(ascii_logical.allocations, 0, "warmed ASCII scan allocated");
    assert_eq!(
        reused_ascii_logical.allocations, 0,
        "warmed reused-table ASCII scan allocated"
    );
    assert_eq!(
        reused_cluster_logical.allocations, 0,
        "warmed reused-cluster ASCII scan allocated"
    );
    assert_eq!(cjk_logical.allocations, 0, "warmed Unicode scan allocated");
    assert_eq!(
        history_logical.allocations, 0,
        "warmed Unicode history sweep allocated"
    );
    assert!(history_logical.hits > 0, "history fixture had no matches");

    let ratio =
        |candidate: Duration, baseline: Duration| candidate.as_secs_f64() / baseline.as_secs_f64();
    assert!(
        ratio(ascii_logical.median, ascii_grid.median) <= 1.10,
        "pristine ASCII reader overhead exceeded 10%"
    );
    assert!(
        ratio(reused_ascii_logical.median, reused_ascii_grid.median) <= 1.20,
        "erased side tables made the ASCII reader more than 20% slower"
    );
    assert!(
        ratio(reused_cluster_logical.median, reused_cluster_grid.median) <= 1.20,
        "erased cluster tables made the ASCII reader more than 20% slower"
    );
}
