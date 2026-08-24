//! **The three-engine harness Pass 4 and Pass 5 drive, and the reason it is not `oracle.rs`.**
//!
//! Session R6. `oracle.rs`'s readers take a byte string and build a terminal per call, which is
//! exactly right for a sweep over a corpus and exactly wrong for a *compound* test: the whole
//! point of a compound test is the **order** of two operations and the state that survives
//! between them, and an operation that is not a byte — `resize` — cannot be expressed as part of
//! a byte string at all. So the harness here is a *live* trio the caller drives step by step.
//!
//! It is a new file rather than an addition to `tests/attrs/mod.rs` on purpose. `attrs/mod.rs`
//! compiles into `oracle.rs` **and** `semantics.rs`; a function added there for a third binary
//! is dead code in the other two, and R9a/R9b is the precedent for what a shared test module
//! costs when two sessions hold it at once. This module compiles into `compound.rs` and
//! `invariants.rs` and into nothing else.
//!
//! **What it deliberately does not do: agree with itself.** wezterm gets `?7h` as an equaliser
//! the way `oracle.rs`'s `wez_term` does — DECAWM's default is not what any test here measures,
//! and without it every wrap comparison would be measuring the constructor. Every other mode is
//! left at each engine's own default, because a harness configured into agreement witnesses
//! nothing (METHOD §6).

#![allow(dead_code)]

use std::sync::Arc;

use mt_core::screen::DEFAULT_SCROLLBACK_LIMIT;
use mt_core::{GridSource, Term};
use rio_vt::ansi::CursorShape;
use rio_vt::crosswords::Crosswords;
use rio_vt::crosswords::grid::Dimensions;
use rio_vt::crosswords::pos::{Column, Line, Pos};
use rio_vt::event::{VoidListener, WindowId};
use rio_vt::performer::handler::Processor;
use wezterm_term::{Terminal, TerminalConfiguration, TerminalSize};

#[derive(Clone, Copy)]
pub struct RioSize {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for RioSize {
    fn total_lines(&self) -> usize {
        self.rows + DEFAULT_SCROLLBACK_LIMIT
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Debug)]
struct HarnessConfig;

impl TerminalConfiguration for HarnessConfig {
    fn scrollback_size(&self) -> usize {
        DEFAULT_SCROLLBACK_LIMIT
    }
    fn color_palette(&self) -> wezterm_term::color::ColorPalette {
        wezterm_term::color::ColorPalette::default()
    }
}

/// **wezterm's replies, made readable.** `Terminal::new` takes the writer by value, so the only
/// way to see what the engine sends back — a mouse report, a device answer — is to hand it one
/// that keeps a handle. Used by the mouse axis, where the *encoder* is the witness and the grid
/// says nothing at all.
#[derive(Clone, Default)]
pub struct Replies(pub std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Replies {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Replies {
    pub fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    pub fn mark(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// **wezterm answers on another thread, and reading the buffer straight after the event is
    /// a race this harness lost before it was written this way.** Taken immediately, `?1000h`
    /// plus a press read back *empty* on four probes out of five and non-empty on the fifth —
    /// which is indistinguishable from an engine declining to report, and would have been
    /// filed as a divergence. Same deadline idiom as `semantics.rs`'s `wez_mouse_after`: an
    /// empty answer is a real result here, so the wait is short and bounded.
    pub fn since(&self, mark: usize) -> Vec<u8> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        loop {
            {
                let buf = self.0.lock().unwrap();
                if buf.len() > mark {
                    return buf[mark..].to_vec();
                }
            }
            if std::time::Instant::now() >= deadline {
                return Vec::new();
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// One row of cell spellings; a blank cell is a single space, never an empty string, so a
/// row's length is always its column count and a column index means the same thing in all
/// three engines.
pub type Row = Vec<String>;

/// All three engines on the same geometry, driven step by step.
pub struct Trio {
    pub mt: Term,
    pub rio: Crosswords<VoidListener>,
    rio_parser: Processor,
    pub wez: Terminal,
    pub cols: u16,
    pub rows: u16,
}

impl Trio {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self::with_replies(cols, rows).0
    }

    /// The same trio, with a handle on what wezterm writes back.
    pub fn with_replies(cols: u16, rows: u16) -> (Self, Replies) {
        let replies = Replies::default();
        let mut wez = Terminal::new(
            TerminalSize {
                rows: rows as usize,
                cols: cols as usize,
                pixel_width: 0,
                pixel_height: 0,
                dpi: 0,
            },
            Arc::new(HarnessConfig),
            "metalterm-oracle",
            "0",
            Box::new(replies.clone()),
        );
        // The equaliser, and only this one — see the module comment.
        wez.advance_bytes(b"\x1b[?7h");
        (
            Self {
                mt: Term::new(cols, rows),
                rio: Crosswords::new(
                    RioSize {
                        cols: cols as usize,
                        rows: rows as usize,
                    },
                    CursorShape::Block,
                    VoidListener,
                    WindowId::from(0u64),
                    0,
                    DEFAULT_SCROLLBACK_LIMIT,
                ),
                rio_parser: Processor::default(),
                wez,
                cols,
                rows,
            },
            replies,
        )
    }

    /// One operation: the same bytes into all three, in the same order as every other call.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.mt.advance(bytes, 0);
        self.rio_parser.advance(&mut self.rio, bytes);
        self.wez.advance_bytes(bytes);
    }

    /// The other operation, and the one that cannot be a byte.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.mt.resize(cols, rows);
        self.rio.resize::<RioSize>(RioSize {
            cols: cols as usize,
            rows: rows as usize,
        });
        self.wez.resize(TerminalSize {
            rows: rows as usize,
            cols: cols as usize,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        });
        self.cols = cols;
        self.rows = rows;
    }

    pub fn mt_rows(&self) -> Vec<Row> {
        (0..self.rows)
            .map(|r| (0..self.cols).map(|c| mt_cell(&self.mt, c, r)).collect())
            .collect()
    }

    pub fn rio_rows(&self) -> Vec<Row> {
        (0..self.rows)
            .map(|r| {
                (0..self.cols)
                    .map(|c| rio_cell(&self.rio, c as usize, i32::from(r)))
                    .collect()
            })
            .collect()
    }

    pub fn wez_rows(&mut self) -> Vec<Row> {
        let (cols, rows) = (self.cols, self.rows);
        let screen = self.wez.screen_mut();
        (0..rows)
            .map(|r| {
                (0..cols)
                    .map(|c| match screen.get_cell(c as usize, i64::from(r)) {
                        Some(cell) if !cell.str().is_empty() && cell.str() != "\0" => {
                            cell.str().to_string()
                        }
                        _ => " ".to_string(),
                    })
                    .collect()
            })
            .collect()
    }

    /// The viewport of all three, as text, one string per row with trailing blanks kept — a
    /// comparison that trims cannot tell a cell that was erased from one that was never written.
    pub fn text(&mut self) -> (Vec<String>, Vec<String>, Vec<String>) {
        let mt = join(&self.mt_rows());
        let rio = join(&self.rio_rows());
        let wez = join(&self.wez_rows());
        (mt, rio, wez)
    }

    /// Scrollback, most recent line last, blanks trimmed at the right — the same shape
    /// `oracle.rs`'s history readers return, so a number here is comparable with one there.
    pub fn history(&mut self) -> (Vec<String>, Vec<String>, Vec<String>) {
        let cols = self.cols;
        // `line_range` spans history *and* the live screen; the live rows are the last
        // `rows` of it, so history ends where they begin — `our_history_of`'s reading.
        let range = self.mt.line_range();
        let history_end = range.end.saturating_sub(u64::from(self.rows));
        let mut chars: Vec<char> = Vec::with_capacity(cols as usize);
        let mut mine: Vec<String> = Vec::new();
        for number in range.start..history_end {
            let line = self
                .mt
                .absolute_line(number)
                .expect("absolute_line answers over exactly the domain line_range names");
            chars.clear();
            line.write_chars(0, cols, &mut chars);
            mine.push(
                chars
                    .iter()
                    .map(|&c| if c == '\0' { ' ' } else { c })
                    .collect::<String>()
                    .trim_end()
                    .to_string(),
            );
        }
        let depth = self.rio.grid.history_size();
        let rio: Vec<String> = (0..depth)
            .rev()
            .map(|i| {
                (0..cols)
                    .map(|c| rio_cell(&self.rio, c as usize, -(i as i32) - 1))
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        // **wezterm's history is read by physical index, never by a negative row.**
        // `get_cell`'s `phys_row` clamps a negative row to zero, so asking for "one line above
        // the top" answers with the top line itself — silently, and it reads like agreement.
        // `oracle.rs`'s `wez_history_of` carries the same note; this reader is the second
        // place that had to learn it, which is the drift a shared module exists to stop.
        let wez: Vec<String> = {
            let cols_u = cols as usize;
            let screen = self.wez.screen_mut();
            let count = screen
                .scrollback_rows()
                .saturating_sub(screen.physical_rows);
            (0..count)
                .map(|phys| {
                    let line = screen.line_mut(phys);
                    (0..cols_u)
                        .map(|c| match line.get_cell(c) {
                            Some(cell) if !cell.str().is_empty() => cell.str().to_string(),
                            _ => " ".to_string(),
                        })
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect()
        };
        (mine, rio, wez)
    }

    pub fn cursors(&mut self) -> ((u16, u16), (u16, u16), (u16, u16)) {
        let m = self.mt.cursor();
        let r = (
            self.rio.grid.cursor.pos.col.0 as u16,
            self.rio.grid.cursor.pos.row.0 as u16,
        );
        let w = {
            let c = self.wez.cursor_pos();
            (c.x as u16, c.y as u16)
        };
        (m, r, w)
    }
}

pub fn mt_cell(term: &Term, col: u16, row: u16) -> String {
    let mut out = String::new();
    match term.cell(col, row) {
        Some(cell) if cell.ch != '\0' => {
            out.push(cell.ch);
            out.extend(cell.marks.into_iter().filter(|&m| m != '\0'));
        }
        _ => out.push(' '),
    }
    out
}

pub fn rio_cell(term: &Crosswords<VoidListener>, col: usize, row: i32) -> String {
    let mut chars = term.grid.cell_text(Pos::new(Line(row), Column(col)));
    let mut out = String::new();
    match chars.next() {
        Some(c) if c != '\0' => out.push(c),
        _ => out.push(' '),
    }
    out.extend(chars);
    out
}

pub fn join(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|r| r.concat()).collect()
}

/// The ink of a grid: every non-blank cell as `(row, col, text)`. The reading a compound test
/// wants when the *columns* may legitimately have moved but the content may not.
pub fn ink(rows: &[Row]) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell != " " {
                out.push((r, c, cell.clone()));
            }
        }
    }
    out
}

/// The same, flattened to the characters alone — what survives an operation that is allowed to
/// move things but not to destroy them.
pub fn text_of(rows: &[Row]) -> String {
    rows.iter()
        .flat_map(|r| r.iter())
        .filter(|c| *c != " ")
        .cloned()
        .collect()
}

// ------------------------------------------------------------ the written corpus (Pass 5) ---
//
// **Why this is not `oracle.rs`'s `random_ops`, and the reason is not convenience.** An
// invariant is a property that holds over *all* operations, so its test is a sweep — and the
// sweep has to reach the operations the invariants are about. `random_ops` reaches ten arms:
// CRLF, `SGR 0..37`, `CUP`, `EL`, an ASCII letter, a five-character Cyrillic sample, and the
// four editing primitives
// (`CSI P/@/M/L`), `DECSTBM`, an East-Asian wide character, and OSC 8/OSC 0 with both
// terminators. **It reaches no resize at all** — a resize is not a byte — and no alt screen, no
// tab stop, no mouse mode, no `RIS`/`DECSTR`, no `DECAWM` toggle. Every one of those is an
// operation a Pass-5 invariant has to survive, so the alphabet below is written rather than
// inherited, and `MT_ORACLE_SEEDS` cannot widen either of them (METHOD §6).
//
// The alphabet is recorded here so a number taken over it can never mean more than it does.

/// One step a sweep can take. `Resize` is the reason this is an enum and not a byte string.
#[derive(Clone, Debug)]
pub enum Op {
    Bytes(Vec<u8>),
    Resize(u16, u16),
}

/// The same splitmix-shaped generator `oracle.rs` uses, restated locally — this module is
/// compiled into different binaries and must not depend on that file's private items.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(
            seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .wrapping_add(0x1234_5678),
        )
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

pub const SWEEP_COLS: u16 = 16;
pub const SWEEP_ROWS: u16 = 6;

/// Fourteen arms. Ten are `random_ops`' alphabet; four — resize, alt screen, tab stops, the
/// resets and mode toggles — are what Pass 5 needed and no seed count could have bought.
pub fn sweep_ops(seed: u64, len: usize) -> Vec<Op> {
    let mut rng = Rng::new(seed);
    (0..len)
        .map(|_| match rng.below(14) {
            0 => Op::Bytes(b"\r\n".to_vec()),
            1 => Op::Bytes(format!("\x1b[{}m", rng.below(38)).into_bytes()),
            2 => Op::Bytes(
                format!(
                    "\x1b[{};{}H",
                    rng.below(SWEEP_ROWS as usize) + 1,
                    rng.below(SWEEP_COLS as usize) + 1
                )
                .into_bytes(),
            ),
            3 => Op::Bytes(b"\x1b[K".to_vec()),
            4 => Op::Bytes(vec![b'a' + (rng.below(26) as u8)]),
            5 => Op::Bytes("абвгд".as_bytes().to_vec()),
            6 => {
                let n = rng.below(4) + 1;
                Op::Bytes(
                    match rng.below(4) {
                        0 => format!("\x1b[{n}P"),
                        1 => format!("\x1b[{n}@"),
                        2 => format!("\x1b[{n}M"),
                        _ => format!("\x1b[{n}L"),
                    }
                    .into_bytes(),
                )
            }
            7 => Op::Bytes(if rng.below(2) == 0 {
                b"\x1b[r".to_vec()
            } else {
                let top = rng.below(3) + 1;
                let bottom = top + 1 + rng.below(SWEEP_ROWS as usize - top);
                format!("\x1b[{top};{bottom}r").into_bytes()
            }),
            8 => {
                const WIDE: [&str; 3] = ["日", "本", "語"];
                Op::Bytes(WIDE[rng.below(WIDE.len())].as_bytes().to_vec())
            }
            9 => Op::Bytes(
                match rng.below(3) {
                    0 => format!("\x1b]8;;https://example.com/{}\x07", rng.below(100)),
                    1 => "\x1b]8;;\x1b\\".to_string(),
                    _ => format!("\x1b]0;title {}\x07", rng.below(100)),
                }
                .into_bytes(),
            ),
            // --- the four arms `random_ops` has no way to reach ---
            10 => Op::Resize(
                (rng.below(SWEEP_COLS as usize - 3) + 4) as u16,
                (rng.below(SWEEP_ROWS as usize - 1) + 2) as u16,
            ),
            11 => Op::Bytes(if rng.below(2) == 0 {
                b"\x1b[?1049h".to_vec()
            } else {
                b"\x1b[?1049l".to_vec()
            }),
            12 => Op::Bytes(match rng.below(3) {
                0 => b"\t".to_vec(),
                1 => b"\x1bH".to_vec(),
                _ => b"\x1b[3g".to_vec(),
            }),
            _ => Op::Bytes(match rng.below(4) {
                0 => b"\x1bc".to_vec(),
                1 => b"\x1b[!p".to_vec(),
                2 => b"\x1b[?7h".to_vec(),
                _ => b"\x1b[?7l".to_vec(),
            }),
        })
        .collect()
}

/// Widen with `MT_SWEEP_SEEDS`, the same convention `MT_ORACLE_SEEDS` and `MT_FUZZ_SEEDS` use.
/// **A separate knob on purpose**: this corpus is a different alphabet, and sharing the name
/// would let a number taken over one be read as a number over the other.
pub fn sweep_seeds() -> u64 {
    std::env::var("MT_SWEEP_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200)
}
