//! Five engines, one corpus — the comparison the plan's exit criterion needs and did not have.
//!
//! Section 7 of the hardening plan says stream D is finished when "parsing is not last of
//! five". The five numbers on record (16 / 60 / 337 / 202 / 197 MB/s) came from a harness
//! that is not in this repository, and `mt-core`'s own stand — `mt-core/tests/
//! parse_throughput.rs` — measures the same *design* of corpus rebuilt from its description,
//! not the same bytes: the same code that scored 16 there scores 10.3 here. So a number from
//! this repository could not be placed in that table, and for two days the criterion was
//! unmeasurable rather than unmet.
//!
//! This runs the foreign engines on **`mt-core`'s corpus**, in the crate that already carries
//! foreign engines as dev-dependencies and is deliberately outside the workspace, so nothing
//! here can reach the product's lockfile.
//!
//! ```text
//! cargo test --release --manifest-path crates/mt-oracle/Cargo.toml --test throughput \
//!     -- --ignored --nocapture
//! ```
//!
//! **What this can and cannot settle.** It ranks all five on one corpus of build output. It
//! does not reproduce the recorded table — different bytes, so the absolute figures will not
//! match it and are not meant to; on this corpus `libghostty` is third rather than first.
//!
//! **The fifth column needs a toolchain, so it hangs off `--features ghostty`** and the
//! output names its absence rather than letting four engines read as a complete comparison:
//!
//! ```text
//! # Zig 0.15.2 exactly — `libghostty-vt-sys` 0.2.1 pins ghostty `a887df42`, and 0.16 is
//! # rejected by its own `requireZig`. 0.15.2 in turn cannot parse the Tahoe SDK and links a
//! # zero-byte binary in silence, so `xcrun --show-sdk-path` is shimmed to an SDK it can read.
//! PATH=<shim>:$PATH LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast \
//!   cargo test --release --manifest-path crates/mt-oracle/Cargo.toml \
//!   --features ghostty --test throughput -- --ignored --nocapture
//! ```
//!
//! Each engine is driven the way its own API intends, and each is given the same scrollback
//! depth. Three traps from the engine survey apply and are handled: `qwertty`'s and
//! `libghostty`'s `max_scrollback` is documented as lines but is **bytes**, so 10 000 there
//! buys a few hundred lines rather than ten thousand; `LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast`
//! is not optional, because this project's release profile sets `debug = 1` for Instruments
//! and ghostty's `build.rs` reads that as "build Zig in Debug", which is 60x slower and
//! perfectly plausible-looking; and `--release` is refused loudly, as `mt-core`'s stand does.
//!
//! **`ours` drives a bare `Term`, and that is the comparable shape, not an oversight**
//! (R9d-03): a bare `Term` accrues `batch_rewrites` indices for the life of the process
//! (~996 K u32 on this corpus, ~3.9 MB) because only `Session::pump` and the renderer clear
//! them — which is why the RAM stands in `mt-core` must use the batch boundary. This stand
//! reports time only, and R9i measured the boundary's effect on this exact corpus at 0–4%
//! with no stable sign across three invocations — under the 14–20% the machine drifts on
//! identical code — while every foreign engine here is driven equally bare through its own
//! parser-to-model API. See `parse_throughput.rs`'s header for the numbers.

use std::time::Instant;

use alacritty_terminal::event::VoidListener as AlacrittyListener;
use alacritty_terminal::grid::Dimensions as AlacrittyDimensions;
use alacritty_terminal::index::{Column as AlacrittyColumn, Line as AlacrittyLine};
use alacritty_terminal::term::{Config as AlacrittyConfig, Term as AlacrittyTerm};
use alacritty_terminal::vte::ansi::Processor as AlacrittyProcessor;
use mt_core::Term;
use qwertty_term_vt::stream::{Stream as QwerttyStream, TerminalHandler as QwerttyHandler};
use qwertty_term_vt::terminal::{Options as QwerttyOptions, Terminal as QwerttyTerminal};
use rio_vt::ansi::CursorShape;
use rio_vt::crosswords::Crosswords;
use rio_vt::event::{VoidListener as RioListener, WindowId};
use rio_vt::performer::handler::Processor as RioProcessor;

#[cfg(feature = "ghostty")]
use libghostty_vt::terminal::{Options as GhosttyOptions, Terminal as GhosttyTerminal};

const COLS: u16 = 200;
const ROWS: u16 = 50;
const LINES: usize = 20_000;
const CHUNK: usize = 64 * 1024;
/// **6, not 5** (R9i, the same correction R1d-01 made to `parse_throughput.rs`'s copy):
/// METHOD §7 requires N ≥ 6, `best_of` takes the min of `RUNS`, and a min over six samples
/// can only be ≤ a min over five of the same distribution, so no recorded figure is
/// re-baselined by the raise.
const RUNS: u32 = 6;
const SCROLLBACK_LINES: usize = 10_000;
/// `qwertty` and `libghostty` count scrollback in bytes despite the documentation; a line of
/// this corpus is about fifty bytes, so this is the byte budget for the same ten thousand.
const SCROLLBACK_BYTES: usize = SCROLLBACK_LINES * 64;
/// The same budget for `libghostty`, which charges far more per row than `qwertty` does:
/// the recorded measurement is ~16 MB for ~9 000 rows, so this is what ten thousand costs.
#[cfg(feature = "ghostty")]
const SCROLLBACK_BYTES_GHOSTTY: usize = 20 * 1024 * 1024;

/// Byte-for-byte the corpus of `mt-core/tests/parse_throughput.rs`.
///
/// Copied rather than shared: `mt-core` exports no test fixtures, and `mt-oracle` is
/// deliberately its own workspace (`Cargo.toml:6`), so it cannot `use` mt-core's test-only
/// generator even if one were exported. Two different guards below, and ORT-05 is the
/// reason there are two: `the_corpus_is_the_one_mt_cores_stand_uses` checks this copy's own
/// length and line count against two hardcoded integers — it cannot see drift that
/// *originates* in mt-core's copy, because it never reads mt-core's file at all.
/// `the_corpus_matches_mt_cores_generator_byte_for_byte_not_just_in_length` is the one that
/// does: it reads `../mt-core/tests/parse_throughput.rs` off disk (filesystem access inside
/// one git checkout, not a Cargo dependency — the workspace separation is unaffected) and
/// compares `build_output`'s source text between the two copies.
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

fn megabytes_per_second(bytes: usize, seconds: f64) -> f64 {
    bytes as f64 / seconds / (1024.0 * 1024.0)
}

fn best_of<F: FnMut()>(mut run: F) -> f64 {
    let mut best = f64::INFINITY;
    for _ in 0..RUNS {
        let started = Instant::now();
        run();
        best = best.min(started.elapsed().as_secs_f64());
    }
    best
}

/// `alacritty_terminal` asks the caller for the grid shape through this trait.
struct Shape;

impl AlacrittyDimensions for Shape {
    fn total_lines(&self) -> usize {
        usize::from(ROWS) + SCROLLBACK_LINES
    }
    fn screen_lines(&self) -> usize {
        usize::from(ROWS)
    }
    fn columns(&self) -> usize {
        usize::from(COLS)
    }
}

/// `rio-vt` wants its own dimensions type.
struct RioSize;

impl rio_vt::crosswords::grid::Dimensions for RioSize {
    fn total_lines(&self) -> usize {
        usize::from(ROWS) + SCROLLBACK_LINES
    }
    fn screen_lines(&self) -> usize {
        usize::from(ROWS)
    }
    fn columns(&self) -> usize {
        usize::from(COLS)
    }
}

fn ours(stream: &[u8], chunked: bool) -> f64 {
    best_of(|| {
        let mut term = Term::new(COLS, ROWS);
        if chunked {
            for chunk in stream.chunks(CHUNK) {
                term.advance(chunk, 0);
            }
        } else {
            term.advance(stream, 0);
        }
    })
}

fn alacritty(stream: &[u8], chunked: bool) -> f64 {
    best_of(|| {
        let config = AlacrittyConfig {
            scrolling_history: SCROLLBACK_LINES,
            ..AlacrittyConfig::default()
        };
        let mut term = AlacrittyTerm::new(config, &Shape, AlacrittyListener);
        // The default `Timeout`, spelled out because `Processor`'s parameter is only
        // defaulted in the type and not inferable from `new()`.
        let mut parser: AlacrittyProcessor<alacritty_terminal::vte::ansi::StdSyncHandler> =
            AlacrittyProcessor::new();
        if chunked {
            for chunk in stream.chunks(CHUNK) {
                parser.advance(&mut term, chunk);
            }
        } else {
            parser.advance(&mut term, stream);
        }
        // Read one cell so nothing above can be optimised away as unobserved.
        std::hint::black_box(term.grid()[AlacrittyLine(0)][AlacrittyColumn(0)].c);
    })
}

fn qwertty(stream: &[u8], chunked: bool) -> f64 {
    best_of(|| {
        let options = QwerttyOptions {
            cols: COLS as _,
            rows: ROWS as _,
            max_scrollback: SCROLLBACK_BYTES,
            ..QwerttyOptions::default()
        };
        let terminal = QwerttyTerminal::new(options);
        let mut stream_handler = QwerttyStream::new(QwerttyHandler::new(terminal));
        if chunked {
            for chunk in stream.chunks(CHUNK) {
                stream_handler.feed(chunk);
            }
        } else {
            stream_handler.feed(stream);
        }
        std::hint::black_box(&stream_handler.handler.terminal);
    })
}

/// The fifth engine, present only when the `ghostty` feature is on.
///
/// **`max_scrollback` is bytes, not lines, whatever the field's own doc comment says.** It
/// is documented as "maximum number of lines" and it is not: 10 000 buys about 197 rows.
/// Feeding it the line count would compare two hundred rows of history against ten
/// thousand and call the result a parser measurement. The recorded trap, and two more —
/// `LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast`, because this project's release profile sets
/// `debug = 1` for Instruments and `build.rs` reads that as "build Zig in Debug", which is
/// 60x slower; and damage has to be cleared by the consumer or every row reports dirty
/// forever — live in the `libghostty-build-on-macos-26` note beside the toolchain recipe.
#[cfg(feature = "ghostty")]
fn ghostty(stream: &[u8], chunked: bool) -> f64 {
    best_of(|| {
        let mut term = GhosttyTerminal::new(GhosttyOptions {
            cols: COLS,
            rows: ROWS,
            max_scrollback: SCROLLBACK_BYTES_GHOSTTY,
        })
        .expect("ghostty terminal");
        if chunked {
            for chunk in stream.chunks(CHUNK) {
                term.vt_write(chunk);
            }
        } else {
            term.vt_write(stream);
        }
        std::hint::black_box(&term);
    })
}

fn rio(stream: &[u8], chunked: bool) -> f64 {
    best_of(|| {
        let mut term = Crosswords::new(
            RioSize,
            CursorShape::Block,
            RioListener,
            WindowId::from(0u64),
            0,
            SCROLLBACK_LINES,
        );
        let mut parser = RioProcessor::default();
        if chunked {
            for chunk in stream.chunks(CHUNK) {
                parser.advance(&mut term, chunk);
            }
        } else {
            parser.advance(&mut term, stream);
        }
        std::hint::black_box(&term);
    })
}

/// The corpus has not drifted from the one `mt-core`'s own stand reports.
///
/// Not decorative: the whole value of this file is that the four columns share bytes, and a
/// copied fixture is the obvious way for that to quietly stop being true. These are the two
/// figures `parse_throughput.rs` prints in its header line.
#[test]
fn the_corpus_is_the_one_mt_cores_stand_uses() {
    let stream = build_output();
    assert_eq!(stream.len(), 1_135_000, "corpus length");
    assert_eq!(
        stream.iter().filter(|&&b| b == b'\n').count(),
        25_000,
        "line feeds"
    );
}

/// ORT-05: the length/line-count guard above is blind to a length-preserving change (a
/// swap like `41/97` → `42/97` moves no byte count) and, being local to this file, is blind
/// to any drift originating in mt-core's copy at all — measured, the same +2500-byte change
/// applied to `mt-core/tests/parse_throughput.rs` left it green while the two corpora
/// demonstrably diverged. This compares `build_output`'s actual source text between the two
/// copies, so both gaps close: content, not just length, and the *other* file, not just
/// this one's echo of it.
#[test]
fn the_corpus_matches_mt_cores_generator_byte_for_byte_not_just_in_length() {
    let ours = extract_fn_body(include_str!("throughput.rs"), "build_output");
    // `find` takes the FIRST `fn build_output(` in the file, which is correct today (the
    // definition is the only occurrence) but silent if a later comment ever adds a second
    // one before it — pin the extraction against a byte the real body must contain, so a
    // wrong span is caught here rather than passing on truncated or unrelated text.
    assert!(
        ours.contains("41/97"),
        "extracted the wrong span for `build_output` in this file — got: {ours:?}"
    );
    let their_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../mt-core/tests/parse_throughput.rs");
    let their_src = std::fs::read_to_string(&their_path)
        .unwrap_or_else(|e| panic!("{}: {e}", their_path.display()));
    let theirs = extract_fn_body(&their_src, "build_output");
    assert!(
        theirs.contains("41/97"),
        "extracted the wrong span for `build_output` in mt-core's copy — got: {theirs:?}"
    );
    assert_eq!(
        ours, theirs,
        "build_output's source text drifted between the two copies — length and line count \
         can both still match a corpus that no longer means the same bytes"
    );
}

/// The body of `fn {name}(...) { ... }`, by brace depth rather than a fixed line count — the
/// two copies are allowed to wrap differently, only the content between the outermost braces
/// has to agree.
fn extract_fn_body<'a>(src: &'a str, name: &str) -> &'a str {
    let needle = format!("fn {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("no `{needle}` in source"));
    let body_start = src[start..]
        .find('{')
        .map(|i| start + i)
        .unwrap_or_else(|| panic!("`{needle}` has no body"));
    let mut depth = 0i32;
    for (i, c) in src[body_start..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[body_start..body_start + i + 1];
                }
            }
            _ => {}
        }
    }
    panic!("`{needle}`'s body never closes its braces");
}

#[test]
#[ignore = "measurement: run with --release, see this file's header"]
fn every_engine_on_one_corpus() {
    assert!(
        !cfg!(debug_assertions),
        "this is a debug build and the numbers would be meaningless — rerun with --release"
    );

    let stream = build_output();
    let n = stream.len();
    println!(
        "corpus {n} bytes over {LINES} lines, grid {COLS}x{ROWS}, scrollback {SCROLLBACK_LINES} lines\n"
    );
    println!("{:<12} {:>12} {:>14}", "engine", "whole", "64 KB chunks");

    for (name, whole, chunked) in [
        ("mt-core", ours(&stream, false), ours(&stream, true)),
        (
            "alacritty",
            alacritty(&stream, false),
            alacritty(&stream, true),
        ),
        ("qwertty", qwertty(&stream, false), qwertty(&stream, true)),
        ("rio-vt", rio(&stream, false), rio(&stream, true)),
        #[cfg(feature = "ghostty")]
        (
            "libghostty",
            ghostty(&stream, false),
            ghostty(&stream, true),
        ),
    ] {
        println!(
            "{name:<12} {:>9.1} MB/s {:>11.1} MB/s",
            megabytes_per_second(n, whole),
            megabytes_per_second(n, chunked)
        );
    }
    #[cfg(not(feature = "ghostty"))]
    println!(
        "\nlibghostty is absent — build with `--features ghostty` and a Zig 0.15.2 toolchain \
         on PATH. Four columns, not five, and the output says so rather than letting a \
         missing engine read as a complete comparison."
    );
}
