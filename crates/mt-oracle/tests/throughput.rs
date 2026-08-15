//! Four engines, one corpus — the comparison the plan's exit criterion needs and did not have.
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
//! **What this can and cannot settle.** It ranks `mt-core` against alacritty, qwertty and rio
//! on one corpus of build output. It does not reproduce the recorded table — different bytes,
//! so the absolute figures will not match it and are not meant to. `libghostty` is absent:
//! it needs a Zig toolchain and an SDK shim to link, which is a fair amount of setup for a
//! fifth column, and its absence is stated rather than papered over — "not last of five" is
//! read here as "not last of the four that can be built from a plain cargo checkout", and
//! the fifth stays an open item.
//!
//! Each engine is driven the way its own API intends, and each is given the same scrollback
//! depth. Two traps from the engine survey apply and are handled: `qwertty`'s
//! `max_scrollback` is documented as lines but is **bytes**, so 10 000 there buys a few
//! hundred lines rather than ten thousand — it is set by bytes to hold a comparable history;
//! and `--release` is refused loudly, exactly as `mt-core`'s stand refuses it.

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

const COLS: u16 = 200;
const ROWS: u16 = 50;
const LINES: usize = 20_000;
const CHUNK: usize = 64 * 1024;
const RUNS: u32 = 5;
const SCROLLBACK_LINES: usize = 10_000;
/// `qwertty` and `libghostty` count scrollback in bytes despite the documentation; a line of
/// this corpus is about fifty bytes, so this is the byte budget for the same ten thousand.
const SCROLLBACK_BYTES: usize = SCROLLBACK_LINES * 64;

/// Byte-for-byte the corpus of `mt-core/tests/parse_throughput.rs`.
///
/// Copied rather than shared: `mt-core` exports no test fixtures, and a copy that drifts is
/// caught by `the_corpus_is_the_one_mt_cores_stand_uses` below, which checks the length and
/// the line count the other file prints.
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

#[test]
#[ignore = "measurement: run with --release, see this file's header"]
fn four_engines_one_corpus() {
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
        ("alacritty", alacritty(&stream, false), alacritty(&stream, true)),
        ("qwertty", qwertty(&stream, false), qwertty(&stream, true)),
        ("rio-vt", rio(&stream, false), rio(&stream, true)),
    ] {
        println!(
            "{name:<12} {:>9.1} MB/s {:>11.1} MB/s",
            megabytes_per_second(n, whole),
            megabytes_per_second(n, chunked)
        );
    }
    println!("\nlibghostty is not here: it needs a Zig toolchain and an SDK shim to link.");
}
