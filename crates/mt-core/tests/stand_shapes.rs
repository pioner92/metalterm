//! The instrument that keeps the measurement stands honest about their own shape (R9d-03).
//!
//! Every RAM figure this repository ever mismeasured was mismeasured the same way: a stand
//! drove `Term::advance` in a loop, and a bare `Term` never clears `Screen::batch_rewrites`
//! — only `Session::pump` and the renderer reach the batch boundary — so the stand accrued
//! one `u32` per rewritten cell for the life of the process and reported the harness as the
//! engine. `fuzz.rs`'s RAM stand read **+68 496 KB** of which **65 288 KB** was this vector.
//!
//! `artifact_counts` is the permanent positive control: it asserts the bare shape *does*
//! accrue (the counter can say "growing") and the batched shape ends at zero (it can say
//! "clean") — a reader stuck at either answer goes red, METHOD §6. The two `#[ignore]`d
//! tests are measurement stands: the bare-vs-batched parse timing (the evidence that the
//! bare timing stands remain valid), and the CJK aligned-vs-straddling print cost (R3i's
//! straddle-spacer path, which no other stand reaches).

use mt_core::Term;

const COLS: u16 = 200;
const ROWS: u16 = 50;
const LINES: usize = 20_000;

/// Byte-identical to parse_throughput.rs's corpus (asserted there at 1_135_000 bytes).
fn build_output() -> Vec<u8> {
    let mut out = Vec::with_capacity(2 << 20);
    for i in 0..LINES {
        match i % 8 {
            0 => out.extend_from_slice(b"\x1b[32m   Compiling\x1b[0m mt-core v0.1.0\r\n"),
            1 => out.extend_from_slice(
                b"    \x1b[1mwarning\x1b[0m: unused variable `n`, consider prefixing it\r\n",
            ),
            2 => out.extend_from_slice(b"   --> crates/mt-core/src/term.rs:1421:9\r\n"),
            3 => out.extend_from_slice(
                b"     |\r\n1421 |         let n = self.rows() - 1;\r\n     |             ^\r\n",
            ),
            4 => out.extend_from_slice(
                b"\x1b[36mnote\x1b[0m: `#[warn(unused)]` on by default, and this line is \
                  long enough to exercise a printable run of some hundreds of bytes rather \
                  than a dozen\r\n",
            ),
            5 => out.extend_from_slice(b"\x1b[33m   Building\x1b[0m [====>      ] 41/97\r\n"),
            6 => out.extend_from_slice(b"    Finished `release` profile in 12.44s\r\n"),
            _ => out.extend_from_slice(b"\r\n"),
        }
    }
    out
}

/// The fuzz.rs sustained-output corpus: 16 MB of 482-byte numbered lines, 120x40 grid.
fn fuzz_line() -> Vec<u8> {
    let mut line = Vec::with_capacity(4096);
    for i in 0..40u32 {
        line.extend_from_slice(format!("line {i:08} ").as_bytes());
    }
    line.push(b'\r');
    line.push(b'\n');
    line
}

/// Does the artifact move the parse stand's TIME? Interleaved best-of-6, both shapes,
/// one process — the tightest back-to-back METHOD §7 allows.
#[test]
#[ignore = "measurement: run with --release"]
fn parse_timing_bare_vs_batched() {
    assert!(!cfg!(debug_assertions), "release only");
    let stream = build_output();
    let mut best_bare = f64::INFINITY;
    let mut best_batched = f64::INFINITY;
    let mut best_bare_chunked = f64::INFINITY;
    let mut best_batched_chunked = f64::INFINITY;
    for _ in 0..6 {
        let t = std::time::Instant::now();
        let mut term = Term::new(COLS, ROWS);
        term.advance(&stream, 0);
        best_bare = best_bare.min(t.elapsed().as_secs_f64());

        let t = std::time::Instant::now();
        let mut term = Term::new(COLS, ROWS);
        term.begin_batch();
        term.advance(&stream, 0);
        term.finish_batch();
        best_batched = best_batched.min(t.elapsed().as_secs_f64());

        let t = std::time::Instant::now();
        let mut term = Term::new(COLS, ROWS);
        for chunk in stream.chunks(64 * 1024) {
            term.advance(chunk, 0);
        }
        best_bare_chunked = best_bare_chunked.min(t.elapsed().as_secs_f64());

        let t = std::time::Instant::now();
        let mut term = Term::new(COLS, ROWS);
        for chunk in stream.chunks(64 * 1024) {
            term.begin_batch();
            term.advance(chunk, 0);
            term.finish_batch();
        }
        best_batched_chunked = best_batched_chunked.min(t.elapsed().as_secs_f64());
    }
    let mbs = |s: f64| stream.len() as f64 / s / (1024.0 * 1024.0);
    println!("whole stream, bare    : {:6.1} MB/s", mbs(best_bare));
    println!("whole stream, batched : {:6.1} MB/s", mbs(best_batched));
    println!(
        "64 KB chunks, bare    : {:6.1} MB/s",
        mbs(best_bare_chunked)
    );
    println!(
        "64 KB chunks, batched : {:6.1} MB/s",
        mbs(best_batched_chunked)
    );
}

/// R3i's deferred target: `put_ext` at the straddle spacer. Aligned CJK never straddles;
/// prefixing one narrow char per line makes the row's last wide char straddle every row.
/// The difference between the two is the straddle path's cost, spacer included.
#[test]
#[ignore = "measurement: run with --release"]
fn cjk_print_cost_aligned_vs_straddling() {
    assert!(!cfg!(debug_assertions), "release only");
    const N_LINES: usize = 10_000;
    // Same rows (2 per line), same characters (1 narrow + 100 wide): `aligned` breaks the
    // line explicitly before the last wide char, `straddling` lets it hit the spacer at
    // column 200 and autowrap. The delta is the straddle path against an explicit wrap.
    let mut aligned = Vec::new();
    let mut straddling = Vec::new();
    for _ in 0..N_LINES {
        aligned.push(b'x');
        for _ in 0..99 {
            aligned.extend_from_slice("中".as_bytes());
        }
        aligned.extend_from_slice(b"\r\n");
        aligned.extend_from_slice("中".as_bytes());
        aligned.extend_from_slice(b"\r\n");
        straddling.push(b'x');
        for _ in 0..100 {
            straddling.extend_from_slice("中".as_bytes());
        }
        straddling.extend_from_slice(b"\r\n");
    }
    let wide_chars = (N_LINES * 100) as f64;
    let mut best_a = f64::INFINITY;
    let mut best_s = f64::INFINITY;
    for _ in 0..6 {
        let t = std::time::Instant::now();
        let mut term = Term::new(COLS, ROWS);
        term.begin_batch();
        term.advance(&aligned, 0);
        term.finish_batch();
        best_a = best_a.min(t.elapsed().as_secs_f64());

        let t = std::time::Instant::now();
        let mut term = Term::new(COLS, ROWS);
        term.begin_batch();
        term.advance(&straddling, 0);
        term.finish_batch();
        best_s = best_s.min(t.elapsed().as_secs_f64());
    }
    println!(
        "aligned    : {:6.1} ms = {:5.1} ns per wide char",
        best_a * 1e3,
        best_a / wide_chars * 1e9
    );
    println!(
        "straddling : {:6.1} ms = {:5.1} ns per wide char ({} straddles)",
        best_s * 1e3,
        best_s / wide_chars * 1e9,
        N_LINES
    );
    println!(
        "delta      : {:6.1} ns per straddled line",
        (best_s - best_a) / N_LINES as f64 * 1e9
    );
}

#[test]
fn artifact_counts() {
    // parse corpus, bare — the parse_throughput.rs shape
    let stream = build_output();
    let mut term = Term::new(COLS, ROWS);
    term.advance(&stream, 0);
    println!(
        "parse corpus, bare        : {} rewrites held",
        term.screen().batch_rewrite_count()
    );

    // parse corpus, product boundary per 64 KB chunk
    let mut term = Term::new(COLS, ROWS);
    let mut peak = 0usize;
    for chunk in stream.chunks(64 * 1024) {
        term.begin_batch();
        term.advance(chunk, 0);
        peak = peak.max(term.screen().batch_rewrite_count());
        term.finish_batch();
    }
    println!(
        "parse corpus, batched     : {} held at end, peak {} per batch",
        term.screen().batch_rewrite_count(),
        peak
    );

    // fuzz corpus, bare — the fuzz.rs sustained_output shape (16 MB)
    let line = fuzz_line();
    let mut term = Term::new(120, 40);
    term.set_history_limit(2_000);
    let mut written = 0usize;
    let mut now = 0u32;
    while written < 16 * 1024 * 1024 {
        now = now.wrapping_add(8);
        term.advance(&line, now);
        written += line.len();
    }
    let held = term.screen().batch_rewrite_count();
    println!(
        "fuzz corpus, bare         : {held} rewrites held = {} KB (u32) at least",
        held * 4 / 1024
    );
    assert!(
        held > 1_000_000,
        "a bare Term fed 16 MB of prints held only {held} rewrite indices — either the \
         boundary is now reached without a Session (update the RAM stands' shape notes) or \
         batch_rewrite_count stopped reading the vector (METHOD §6: a reader stuck at one \
         answer)"
    );

    // fuzz corpus, product boundary per advance
    let mut term = Term::new(120, 40);
    term.set_history_limit(2_000);
    let mut written = 0usize;
    let mut now = 0u32;
    let mut peak = 0usize;
    while written < 16 * 1024 * 1024 {
        now = now.wrapping_add(8);
        term.begin_batch();
        term.advance(&line, now);
        peak = peak.max(term.screen().batch_rewrite_count());
        term.finish_batch();
        written += line.len();
    }
    println!(
        "fuzz corpus, batched      : {} held at end, peak {} per batch",
        term.screen().batch_rewrite_count(),
        peak
    );
    assert_eq!(
        term.screen().batch_rewrite_count(),
        0,
        "the product's batch boundary no longer clears batch_rewrites — every Session-shaped \
         RAM figure is measuring growth again"
    );
    assert!(
        peak > 0,
        "the batched drive recorded no rewrites at all — the counter is blind"
    );
}
