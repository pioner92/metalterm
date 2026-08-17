//! **Pass 2 — semantic correctness.** Differential probes for behaviours Pass 1 recorded as
//! implemented (`MT = YES` or `PARTIAL`) but never put under a runtime witness.
//!
//! Pass 1 answered "what appears to be implemented?" by reading dispatch surfaces. This file
//! answers a different question — *can the behaviour be proved correct?* — and the only
//! admissible evidence is observable terminal state after the same bytes, on more than one
//! engine.
//!
//! Three rules this file is built to obey, each from `audit/METHOD.md`:
//!
//! 1. **§6 — every new reader needs a positive control.** A comparison function stuck at
//!    "agree" is indistinguishable from agreement. Every reader below has a case where the
//!    engines genuinely differ, and that case is a `#[test]`, not a comment.
//! 2. **§6 — the oracle's silence is evidence only inside its alphabet.** Where an engine
//!    cannot observe a behaviour (rio and alacritty encode no input at all), it is not
//!    counted as a witness. That is recorded, not papered over.
//! 3. **§10 — an item without a command and its output is unverified.** Every verdict in
//!    `audit-correctness/passes/SEMANTIC-CORRECTNESS.md` traces to a test here.
//!
//! Nothing in this file changes production semantics: it constructs terminals, feeds bytes
//! and reads state back. The helper block is copied from `tests/oracle.rs` rather than
//! shared — a separate test binary cannot import it, and restructuring 3901 lines mid-audit
//! would put the existing evidence at risk.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use mt_core::screen::DEFAULT_SCROLLBACK_LIMIT;
use mt_core::{GridSource, Term};
use rio_vt::ansi::CursorShape;
use rio_vt::crosswords::Crosswords;
use rio_vt::crosswords::grid::Dimensions;
use rio_vt::crosswords::pos::{Column, Line, Pos};
use rio_vt::event::{EventListener, RioEvent, VoidListener, WindowId};
use rio_vt::performer::handler::Processor;
use wezterm_term::{Terminal, TerminalConfiguration, TerminalSize};

// ============================================================ harness ===
// Copied from `tests/oracle.rs`; see the doc comments there for why each one is shaped the
// way it is. Behaviour must stay identical, or the two files would be measuring different
// terminals and their verdicts could not be read together.

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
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
struct OracleConfig;

impl TerminalConfiguration for OracleConfig {
    fn scrollback_size(&self) -> usize {
        DEFAULT_SCROLLBACK_LIMIT
    }
    fn color_palette(&self) -> wezterm_term::color::ColorPalette {
        wezterm_term::color::ColorPalette::default()
    }
}

/// A cell's full text: base character plus combining marks. A blank base folds to a space so
/// the three engines spell an untouched cell the same way.
fn ours(term: &Term, col: u16, row: u16) -> String {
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

fn rio_cell(term: &Crosswords<VoidListener>, col: usize, row: i32) -> String {
    let mut chars = term.grid.cell_text(Pos::new(Line(row), Column(col)));
    let mut out = String::new();
    match chars.next() {
        Some(c) if c != '\0' => out.push(c),
        _ => out.push(' '),
    }
    out.extend(chars);
    out
}

/// Our grid as one string per row — the shape every comparison below reads.
fn our_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    our_rows_of(&term, cols, rows)
}

fn our_rows_of(term: &Term, cols: u16, rows: u16) -> Vec<String> {
    (0..rows).map(|row| (0..cols).map(|col| ours(term, col, row)).collect()).collect()
}

fn rio_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut term = rio_term(cols, rows);
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    rio_rows_of(&term, cols, rows)
}

fn rio_term(cols: u16, rows: u16) -> Crosswords<VoidListener> {
    Crosswords::new(
        Size { cols: cols as usize, rows: rows as usize },
        CursorShape::Block,
        VoidListener,
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    )
}

fn rio_rows_of(term: &Crosswords<VoidListener>, cols: u16, rows: u16) -> Vec<String> {
    (0..rows)
        .map(|row| (0..cols).map(|col| rio_cell(term, col as usize, i32::from(row))).collect())
        .collect()
}

/// The bare wezterm constructor — **no `?7h` equaliser**. Every probe here builds through
/// this one rather than `oracle.rs`'s `wez_term`, because half of what this file measures
/// (editing at the last column, HT under a deferred wrap, alt-screen resize) has autowrap as
/// its variable, and injecting the mode first would make the harness's own byte the answer.
fn wez_term_raw(cols: u16, rows: u16, writer: Box<dyn std::io::Write + Send>) -> Terminal {
    Terminal::new(
        TerminalSize {
            rows: rows as usize,
            cols: cols as usize,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        },
        Arc::new(OracleConfig),
        "metalterm-oracle",
        "0",
        writer,
    )
}

fn wez_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut term = wez_term_raw(cols, rows, Box::new(Vec::new()));
    term.advance_bytes(bytes);
    wez_rows_of(&mut term, cols, rows)
}

fn wez_rows_of(term: &mut Terminal, cols: u16, rows: u16) -> Vec<String> {
    let screen = term.screen_mut();
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|col| match screen.get_cell(col as usize, i64::from(row)) {
                    Some(cell) if !cell.str().is_empty() => cell.str().to_string(),
                    _ => " ".to_string(),
                })
                .collect()
        })
        .collect()
}

// --------------------------------------------------- the third lineage ---
// `oracle.rs` reaches for `qwertty-term-vt` only to break a tie, and this file needs it far
// more often. The reason is structural and it is the whole point of group A: **`mt-core` and
// `rio` are not independent witnesses of parser behaviour.** `mt-core` pins `vte` 0.14,
// `alacritty_terminal` 0.26 pins `vte` 0.15, and rio carries alacritty's architecture — the
// C1 ground-dispatch branch this file measures is byte-identical at `src/lib.rs:633` in both
// vte versions. Where the question is "what does the parser do", rio agreeing with us is the
// same engine agreeing with itself.
//
// `qwertty-term-vt` is a port of ghostty's terminal core: a third architecture with a parser
// of its own, and neither vte's nor wezterm's relative.

fn qw_stream(cols: u16, rows: u16) -> qwertty_term_vt::stream::Stream<qwertty_term_vt::stream::TerminalHandler> {
    qwertty_term_vt::stream::Stream::new(qwertty_term_vt::stream::TerminalHandler::new(
        qwertty_term_vt::terminal::Terminal::new(qwertty_term_vt::terminal::Options {
            cols: cols as _,
            rows: rows as _,
            ..Default::default()
        }),
    ))
}

/// qwertty's visible screen, one string per row.
///
/// Read through the engine's own `dump_string`, which trims trailing blanks and drops
/// blank rows at the end, so every row here is compared **trimmed** — see `trimmed`.
fn qw_rows(bytes: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let mut stream = qw_stream(cols, rows);
    stream.feed(bytes);
    qw_rows_of(&stream.handler.terminal, rows)
}

fn qw_rows_of(term: &qwertty_term_vt::terminal::Terminal, rows: u16) -> Vec<String> {
    let dump = term.screen().dump_string(qwertty_term_vt::point::Tag::Screen, false);
    let mut out: Vec<String> = dump.split('\n').map(str::to_string).collect();
    out.resize(rows as usize, String::new());
    out
}

fn qw_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut stream = qw_stream(cols, rows);
    stream.feed(bytes);
    let cursor = &stream.handler.terminal.screen().cursor;
    (cursor.x as u16, cursor.y as u16)
}

/// Rows with trailing blanks removed — the only shape all four engines can be compared in,
/// because qwertty's dump trims and the other three pad.
fn trimmed(rows: &[String]) -> Vec<String> {
    rows.iter().map(|r| r.trim_end().to_string()).collect()
}

/// What four engines make of the same bytes, trimmed for comparison. Used wherever the
/// question is one rio cannot independently witness.
fn four_rows(bytes: &[u8], cols: u16, rows: u16) -> Four<Vec<String>> {
    Four {
        mt: trimmed(&our_rows(bytes, cols, rows)),
        rio: trimmed(&rio_rows(bytes, cols, rows)),
        wez: trimmed(&wez_rows(bytes, cols, rows)),
        qw: trimmed(&qw_rows(bytes, cols, rows)),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Four<T> {
    mt: T,
    rio: T,
    wez: T,
    qw: T,
}

impl<T: PartialEq + std::fmt::Debug> Four<T> {
    fn report(&self, label: &str) {
        println!(
            "{label}\n  mt   {:?}\n  rio  {:?}\n  wez  {:?}\n  qw   {:?}",
            self.mt, self.rio, self.wez, self.qw
        );
    }
    /// The three witnesses agree with each other and we do not — the consensus rule, with
    /// the independent-lineage requirement actually met.
    fn ours_alone(&self) -> bool {
        self.rio == self.wez && self.wez == self.qw && self.mt != self.rio
    }
}

/// Cursor position, in the one coordinate space all three can be read in: 0-based column and
/// 0-based visible row.
fn our_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut term = Term::new(cols, rows);
    term.advance(bytes, 0);
    term.cursor()
}

fn rio_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut term = rio_term(cols, rows);
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    let pos = term.grid.cursor.pos;
    (pos.col.0 as u16, pos.row.0 as u16)
}

fn wez_cursor(bytes: &[u8], cols: u16, rows: u16) -> (u16, u16) {
    let mut term = wez_term_raw(cols, rows, Box::new(Vec::new()));
    term.advance_bytes(bytes);
    let pos = term.cursor_pos();
    (pos.x as u16, pos.y as u16)
}

/// What three engines make of the same bytes, in one value, so a verdict can name the shape
/// of the disagreement rather than just its existence.
#[derive(Debug, PartialEq, Eq)]
struct Three<T> {
    mt: T,
    rio: T,
    wez: T,
}

impl<T: PartialEq> Three<T> {
    /// All three agree.
    fn unanimous(&self) -> bool {
        self.mt == self.rio && self.rio == self.wez
    }
    /// The consensus rule from `oracle.rs`: the two witnesses agree with each other and we
    /// do not. That, and only that, makes the bug ours.
    fn ours_alone(&self) -> bool {
        self.rio == self.wez && self.mt != self.rio
    }
    /// The witnesses disagree with each other, so there is no consensus to be wrong about.
    fn witnesses_split(&self) -> bool {
        self.rio != self.wez
    }
}

fn three_rows(bytes: &[u8], cols: u16, rows: u16) -> Three<Vec<String>> {
    Three {
        mt: our_rows(bytes, cols, rows),
        rio: rio_rows(bytes, cols, rows),
        wez: wez_rows(bytes, cols, rows),
    }
}

fn three_cursor(bytes: &[u8], cols: u16, rows: u16) -> Three<(u16, u16)> {
    Three {
        mt: our_cursor(bytes, cols, rows),
        rio: rio_cursor(bytes, cols, rows),
        wez: wez_cursor(bytes, cols, rows),
    }
}

// ------------------------------------------------------------- replies ---

/// Collects what rio wants to write back to the child.
#[derive(Clone, Default)]
struct Collector(Rc<RefCell<Vec<u8>>>);

impl EventListener for Collector {
    fn send_event(&self, event: RioEvent, _id: WindowId) {
        match event {
            RioEvent::PtyWrite(_route, text) => {
                self.0.borrow_mut().extend_from_slice(text.as_bytes());
            }
            // **rio does not answer a colour query on the `PtyWrite` path**, and reading only
            // that path is a reader artifact this pass nearly published. alacritty's lineage
            // routes colour queries as a separate event carrying a *formatter* — the embedder
            // owns the palette, so the engine hands back "here is the index and here is how
            // to spell the answer" and expects the embedder to look the colour up.
            //
            // The first version of this collector handled only `PtyWrite`, saw nothing, and
            // concluded rio implements no OSC colour query at all. The reply positive control
            // did not catch it because CPR and DA1 are both CSI and both genuinely on the
            // `PtyWrite` path — the control was sound, it just never exercised this one.
            //
            // Standing in for the embedder here: rio's own default palette, resolved the way
            // its `Crosswords` would, then formatted by the closure the engine supplied.
            RioEvent::ColorRequest(_route, index, formatter) => {
                let colour = rio_default_colour(index);
                self.0.borrow_mut().extend_from_slice(formatter(colour).as_bytes());
            }
            _ => {}
        }
    }
}

/// The colour an embedder would supply for `index`, from rio's own default table.
///
/// Only the shape of the answer is compared, never the colour itself — three engines with
/// three themes must differ there — so this needs to be *a* plausible palette, not a
/// specific one. What it must not be is a constant, which would make every index look alike.
fn rio_default_colour(index: usize) -> rio_vt::config::colors::ColorRgb {
    use rio_vt::config::colors::ColorRgb;
    match index {
        // The sixteen ANSI slots, spread so no two collide.
        0..=15 => {
            let n = index as u8;
            ColorRgb { r: n.wrapping_mul(17), g: n.wrapping_mul(9), b: n.wrapping_mul(5) }
        }
        // The 6×6×6 cube.
        16..=231 => {
            let i = (index - 16) as u8;
            ColorRgb { r: (i / 36) * 51, g: ((i / 6) % 6) * 51, b: (i % 6) * 51 }
        }
        // The greyscale ramp.
        232..=255 => {
            let level = 8 + (index as u8 - 232) * 10;
            ColorRgb { r: level, g: level, b: level }
        }
        // Foreground, background, cursor and the rest of rio's named slots.
        _ => ColorRgb { r: 0x80, g: 0x80, b: 0x80 },
    }
}

fn our_reply(bytes: &[u8]) -> Vec<u8> {
    let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    term.advance(bytes, 0);
    term.state.reply.clone()
}

fn rio_reply(bytes: &[u8]) -> Vec<u8> {
    let collector = Collector::default();
    let mut term = Crosswords::new(
        Size { cols: SWEEP_COLS as usize, rows: SWEEP_ROWS as usize },
        CursorShape::Block,
        collector.clone(),
        WindowId::from(0u64),
        0,
        DEFAULT_SCROLLBACK_LIMIT,
    );
    let mut parser = Processor::default();
    parser.advance(&mut term, bytes);
    let out = collector.0.borrow().clone();
    out
}

#[derive(Clone, Default)]
struct WezReplies(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for WezReplies {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("the writer thread is the only other holder").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What wezterm sent back, once it has actually sent it.
///
/// **wezterm's replies are asynchronous** — its writer is a `BufWriter<ThreadedWriter>` and
/// nothing joins that thread, so reading straight after `advance_bytes` usually returns
/// nothing. `oracle.rs` solves this with a DA1 sentinel; **this file cannot**, because DA1
/// is itself one of the things under test here (I1) and a sentinel that shares its final
/// byte would eat the answer it was sent to bracket.
///
/// **Choosing the sentinel is the whole difficulty, and the first two choices were wrong.**
///
/// `oracle.rs` uses DA1 and cuts at the last ESC. This file cannot: DA1 is itself under test
/// (I1), so that sentinel would eat the answer it was sent to bracket. The second attempt
/// used DSR 5 (`CSI 5 n` → `CSI 0 n`) and failed the same way for the same reason, one row
/// over — `i4_i5_positional_replies_are_byte_identical` probes DSR 5, the probe's answer and
/// the sentinel's answer were the identical four bytes, and stripping "the sentinel" removed
/// the real answer and reported wezterm silent. It was caught by an assertion rather than by
/// reading, which is the only reason it is not in the results.
///
/// The sentinel used now is a **CPR from a reserved cell**: `\x1b[?6l\x1b[4;17H\x1b[6n`,
/// whose answer is the unique suffix `\x1b[4;17R`.
///
/// - `?6l` first, so an origin mode a probe may have left set cannot move where the CUP
///   lands and change the sentinel's own reply into something the wait never sees.
/// - The cursor move happens **after** the probe has already produced its answer, so it
///   cannot alter what is being measured.
/// - **Row 4, column 17 is reserved.** No probe in this file may query CPR from that cell,
///   which is the invariant that keeps this sentinel unambiguous where the previous two were
///   not. `control_the_wez_sentinel_survives_a_probe_that_answers_like_it` guards it.
/// The reserved cell, and the two byte strings that bracket every wezterm reply.
const SENTINEL_REQUEST: &[u8] = b"\x1b[?6l\x1b[4;17H\x1b[6n";
const SENTINEL_ANSWER: &[u8] = b"\x1b[4;17R";

fn wez_reply(bytes: &[u8]) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(bytes);
    term.advance_bytes(SENTINEL_REQUEST);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        {
            let buf = replies.0.lock().expect("the writer thread is the only other holder");
            if buf.ends_with(SENTINEL_ANSWER) {
                return buf[..buf.len() - SENTINEL_ANSWER.len()].to_vec();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "wezterm never answered the CPR sentinel — the reply thread is not running, or a \
             probe left the terminal unable to place the caret at the reserved cell"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn three_replies(bytes: &[u8]) -> Three<Vec<u8>> {
    Three { mt: our_reply(bytes), rio: rio_reply(bytes), wez: wez_reply(bytes) }
}

fn show(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace('\x1b', "\\e")
}

const SWEEP_COLS: u16 = 20;
const SWEEP_ROWS: u16 = 6;

// ==================================================== positive controls ===
// METHOD.md §6. Each reader below must be shown able to say **both** things before any of
// its "they agree" verdicts is worth reading. A reader stuck at "yes" passes as quietly as
// one stuck at "no".

/// The grid reader can see a difference. `MAX_MARKS = 3` is our own documented cap, so a
/// fourth combining mark is a divergence that exists by construction — if `three_rows`
/// reported unanimity here it would be reporting nothing at all.
#[test]
fn control_the_grid_reader_can_see_a_divergence() {
    let three = three_rows("e\u{0300}\u{0301}\u{0302}\u{0303}".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    assert!(
        !three.unanimous(),
        "the grid reader reported three engines identical past our own mark cap — it is \
         measuring nothing.\n  mt  {:?}\n  rio {:?}\n  wez {:?}",
        three.mt[0], three.rio[0], three.wez[0]
    );
    // And the other half of the control: on ordinary text it must *not* cry divergence.
    let plain = three_rows(b"hello", SWEEP_COLS, SWEEP_ROWS);
    assert!(plain.unanimous(), "the grid reader called plain ASCII a divergence: {plain:?}");
}

/// The fourth reader is wired to a live engine and is not answering a constant. Two
/// different strings must read back differently, and ordinary text must read back as itself
/// — a `dump_string` pointed at the wrong tag would return empty for everything and quietly
/// turn every tie-break into "the witnesses agree".
#[test]
fn control_the_qwertty_reader_reads_a_live_screen() {
    let hello = qw_rows(b"hello", SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(hello[0], "hello", "the qwertty reader is not seeing plain text: {hello:?}");
    let other = qw_rows(b"world", SWEEP_COLS, SWEEP_ROWS);
    assert_ne!(hello[0], other[0], "the qwertty reader answers a constant");
    let placed = qw_cursor(b"\x1b[3;5H", SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(placed, (4, 2), "the qwertty cursor reader is not tracking CUP: {placed:?}");
}

/// The cursor reader can see a difference, and it is not stuck at (0,0). CUP to a known
/// place must read back as that place on all three; a deliberately out-of-range CUP is the
/// divergence half.
#[test]
fn control_the_cursor_reader_can_see_both_answers() {
    let placed = three_cursor(b"\x1b[3;5H", SWEEP_COLS, SWEEP_ROWS);
    assert_eq!(placed.mt, (4, 2), "our own CUP is not being read: {placed:?}");
    assert!(placed.unanimous(), "CUP to an in-range cell disagreed: {placed:?}");
    let moved = three_cursor(b"\x1b[1;1H", SWEEP_COLS, SWEEP_ROWS);
    assert_ne!(placed.mt, moved.mt, "the cursor reader answers a constant");
}

/// The reply reader can see a difference, and — the failure this control exists for — it is
/// not returning empty for everything. `oracle.rs` documents the exact bug: a first version
/// of the wezterm reader answered `Silent` to all 66 questions and the gate passed while
/// measuring nothing on a third of the evidence.
#[test]
fn control_the_reply_reader_sees_a_real_answer_from_each_engine() {
    let three = three_replies(b"\x1b[6n");
    for (name, reply) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
        assert!(!reply.is_empty(), "{name} answered CPR with nothing — the reader is blind");
        assert!(
            reply.ends_with(b"R"),
            "{name} answered CPR with {:?}, which is not a CPR",
            show(reply)
        );
    }
    // The divergence half: DA1's answer is an identity and the three do not share one.
    let da1 = three_replies(b"\x1b[c");
    assert!(
        !da1.unanimous(),
        "three engines returned byte-identical DA1 answers — the reply reader is \
         collapsing them.\n  mt  {:?}\n  rio {:?}\n  wez {:?}",
        show(&da1.mt),
        show(&da1.rio),
        show(&da1.wez)
    );
}

/// The wezterm sentinel does not eat the answer it brackets. This is the specific trap the
/// DSR-5 choice exists for: `oracle.rs`'s DA1 sentinel cuts at the last ESC, which would
/// silently swallow a DA1 answer under test.
#[test]
fn control_the_wez_sentinel_does_not_swallow_a_da1_answer() {
    let da1 = wez_reply(b"\x1b[c");
    assert!(
        !da1.is_empty() && da1.ends_with(b"c"),
        "the sentinel ate wezterm's DA1 answer: {:?}",
        show(&da1)
    );
    // Nothing asked, nothing answered — the sentinel's own reply must not leak through.
    assert!(wez_reply(b"").is_empty(), "the sentinel's own answer leaked into the result");
}

/// **The guard for the reserved cell**, and for the failure that already happened twice.
///
/// A sentinel whose answer a probe can also produce silently deletes that probe's answer and
/// reports the engine silent. DA1 did it (which is why `oracle.rs`'s sentinel is unusable
/// here) and DSR 5 did it again on I4. This test asks the two queries whose answers are
/// closest in shape to the sentinel's and requires both to survive.
#[test]
fn control_the_wez_sentinel_survives_a_probe_that_answers_like_it() {
    // A DSR 5 — the sentinel that failed — must now come back whole.
    let dsr = wez_reply(b"\x1b[5n");
    assert_eq!(dsr, b"\x1b[0n", "the DSR 5 answer was eaten again");
    // A CPR from a cell that is *not* the reserved one must come back whole.
    let cpr = wez_reply(b"\x1b[2;3H\x1b[6n");
    assert_eq!(cpr, b"\x1b[2;3R", "an ordinary CPR was eaten by the CPR sentinel");
    // And two answers in one batch must both survive, in order.
    let both = wez_reply(b"\x1b[5n\x1b[2;3H\x1b[6n");
    assert_eq!(both, b"\x1b[0n\x1b[2;3R", "the sentinel truncated a multi-answer batch");
}

// ======================================================= A. parser layer ===
// The four rows Pass 1 left UNKNOWN. All of them belong to `vte` 0.14's DFA rather than to
// `mt-core`, which is why reading `term.rs` could not settle them; each is settled here by
// what comes out the other side.

/// **A4 — C1 8-bit controls (0x80–0x9F).**
///
/// Read from `vte` 0.14.1 `src/lib.rs:633` before the probe was written, so the probe is
/// confirming a mechanism rather than fishing:
///
/// ```text
/// // Execute C1 escapes or emit replacement character.
/// if len == 1 && bytes[valid_bytes] <= 0x9F {
///     performer.execute(bytes[valid_bytes]);
/// } else {
///     performer.print('\u{fffd}');
/// }
/// ```
///
/// So 0.14 delivers a raw C1 byte to `Perform::execute` — it does **not** enter the CSI/OSC/
/// DCS state a C1 introducer names, for any byte in the range. `mt-core`'s `execute` had no
/// arm above 0x1B, so `0x9B` was dropped and the bytes that followed it printed as literal
/// text; since R3-03 the byte prints U+FFFD and the rest still prints as text.
///
/// The observable question is therefore: does `\x9b31m` set SGR red, or paint `31m`?
#[test]
fn a4_eight_bit_csi_is_not_a_csi_introducer() {
    // Both spellings of "SGR 31, then a letter".
    let seven_bit = b"\x1b[31mX";
    let eight_bit = b"\x9b31mX";

    let seven = three_rows(seven_bit, SWEEP_COLS, SWEEP_ROWS);
    assert!(seven.unanimous(), "the 7-bit control case must agree first: {:?}", seven.mt[0]);
    assert_eq!(seven.mt[0].trim_end(), "X", "7-bit CSI should consume the parameters");

    // Four engines, because rio cannot witness this one: it carries the same vte ground
    // dispatch we do, so its agreement is our own parser agreeing with itself.
    let eight = four_rows(eight_bit, SWEEP_COLS, SWEEP_ROWS);
    eight.report("A4 8-bit CSI \\x9b31mX — \"X\" iff 0x9b introduces a CSI");

    // **Measured 2026-08-16, and the witnesses split three ways** — this is not the shape
    // the row was expected to have, and the assertions below pin the real one so a change
    // in any engine reddens instead of passing.
    //
    // The split is along a real fault line, not noise. In a UTF-8 terminal 0x80–0x9F are
    // invalid standalone bytes, not controls; vte and ghostty both take that position and
    // wezterm keeps the legacy ECMA-48 8-bit reading. So the substantive question — *is a
    // raw C1 byte a control introducer* — is settled **against** wezterm by two independent
    // lineages, and we are with the majority.
    assert_eq!(eight.wez[0], "X", "wezterm should honour 0x9B as an 8-bit CSI introducer");
    for (name, rows) in [("mt", &eight.mt), ("qw", &eight.qw)] {
        assert_eq!(
            rows[0], "\u{fffd}31mX",
            "{name}: 0x9B is invalid UTF-8 — neither a control introducer nor a glyph"
        );
    }

    // **A4's residue half, closed by R3-03 on 2026-08-17.** What was left after the
    // substantive question was a residue with no consensus behind it: the byte *vanished* on
    // our side and painted U+FFFD on ghostty's, one lineage each, wezterm abstaining because
    // it had consumed the byte as a control. `execute`'s new `0x80..=0x9f` arm puts the
    // residue on the same lineage we already agreed with, and the two rows are now identical
    // — which is why `mt` is asserted in the loop above rather than on a line of its own.
    //
    // rio is what makes this a residue question rather than a dispatch one: it carries the
    // same vte ground dispatch we do, so 0x9B is not a CSI introducer there either, and its
    // own `Perform` still drops the byte — the state we have just left.
    assert_eq!(eight.rio[0], "31mX", "rio drops the byte vte handed it, as we used to");
}

/// **A2 — invalid UTF-8 → U+FFFD**, the row A4 turned out to constrain.
///
/// Pass 1 recorded A2 as `FULL` at MEDIUM confidence with the note "delegated to `vte`'s
/// DFA; not separately asserted". The C1 branch measured above shows the delegation is not
/// uniform: `vte` 0.14 emits U+FFFD for an invalid byte **except** in `0x80..=0x9F`, where
/// it calls `execute()` instead — and `mt-core` has no `execute` arm there, so those thirty-
/// two bytes are the one invalid-UTF-8 range that leaves no replacement character.
///
/// This probe separates the two ranges so the row can be graded on what actually happens.
///
/// **Fixed 2026-08-17 (R3-03).** `execute` now has an arm for `0x80..=0x9f`, so the exception
/// the old name recorded is gone — hence the rename from
/// `a2_invalid_utf8_yields_fffd_except_in_the_c1_range`. The sweep at the end is the control
/// METHOD §6 asks for: it shows the new arm answers for the *whole* range rather than for the
/// one byte the defect was measured on — all thirty-two, with no byte reaching anything else.
#[test]
fn a2_invalid_utf8_yields_fffd_in_and_out_of_the_c1_range() {
    // Outside the C1 range: a lone 0xFF is invalid under any reading.
    let outside = four_rows(b"a\xffb", SWEEP_COLS, SWEEP_ROWS);
    outside.report("A2 lone 0xFF");
    assert_eq!(outside.mt[0], "a\u{fffd}b", "invalid UTF-8 outside C1 must give U+FFFD");
    assert_eq!(outside.qw[0], outside.mt[0], "the independent lineage agrees on the ordinary case");

    // Inside it: the same question, and now the same answer — on both engines.
    let inside = four_rows(b"a\x9bb", SWEEP_COLS, SWEEP_ROWS);
    inside.report("A2 lone 0x9B");
    for (name, rows) in [("mt", &inside.mt), ("qw", &inside.qw)] {
        assert_eq!(
            rows[0], "a\u{fffd}b",
            "{name}: a raw C1 byte is invalid UTF-8 like any other byte"
        );
    }

    // The whole range, byte by byte — measured, not assumed. **All thirty-two answer**, and
    // the vte source quoted above `a4_eight_bit_csi_is_not_a_csi_introducer` is why: in UTF-8
    // mode a single invalid byte `<= 0x9F` goes to `execute` unconditionally, so none of these
    // opens the DCS/SOS/PM/APC string state its 8-bit reading would name. Written as a sweep
    // rather than the one measured byte because "the arm is not reached for this value" and
    // "the arm is wrong" are opposite results, and only a sweep can tell them apart.
    let mut answered = Vec::new();
    for byte in 0x80u8..=0x9f {
        let row = four_rows(&[b'a', byte, b'b'], SWEEP_COLS, SWEEP_ROWS).mt[0].clone();
        if row == "a\u{fffd}b" {
            answered.push(byte);
        } else {
            panic!("0x{byte:02x} produced {row:?} — a byte in the range reached something else");
        }
    }
    println!("A2 C1 sweep: {} of 32 answer U+FFFD", answered.len());
    assert_eq!(answered.len(), 32, "every byte in the C1 range must announce itself");
}

/// **A4, the other five introducers.** If the mechanism above is what governs, every 8-bit
/// C1 spelling collapses to the same answer: the byte is executed (and ignored), and the
/// payload that followed lands on screen as text. Measured for DCS/OSC/APC/PM/SOS so the
/// verdict covers the family and not one member of it.
#[test]
fn a4_every_eight_bit_c1_introducer_measured() {
    for (name, intro) in [
        ("DCS 0x90", 0x90u8),
        ("SOS 0x98", 0x98),
        ("CSI 0x9b", 0x9b),
        ("OSC 0x9d", 0x9d),
        ("PM  0x9e", 0x9e),
        ("APC 0x9f", 0x9f),
    ] {
        // A payload with no bytes that would be special in ground state, then a marker.
        // `w` and `z` are deliberately not CSI final bytes, so the CSI row measures the
        // introducer rather than an accidental dispatch inside the payload.
        let mut bytes = vec![intro];
        bytes.extend_from_slice(b"www\x1b\\Z");
        let four = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "A4 {name}: mt {:?} | rio {:?} | wez {:?} | qw {:?}",
            four.mt[0], four.rio[0], four.wez[0], four.qw[0]
        );
    }
}

/// **A10 / A11 / K7 — APC, PM and SOS strings.**
///
/// Settled at the source first: `vte` 0.14.1's `Perform` trait (`src/lib.rs:761-825`) has
/// exactly seven methods — `print`, `execute`, `hook`, `put`, `unhook`, `osc_dispatch`,
/// `csi_dispatch`, `esc_dispatch` — and **no APC, PM or SOS hook of any kind**. There is
/// therefore nothing for `mt-core` to implement or to have omitted: if the DFA recognises
/// these strings it consumes them silently, and if it does not, their bytes reach `print`.
///
/// That is the observable question, and the one this probe asks: after a complete
/// `ESC _ … ST`, does a following `Z` land at column 0 with no payload painted?
#[test]
fn a10_a11_k7_apc_pm_sos_are_consumed_not_painted() {
    for (row_id, name, opener) in [
        ("A10", "APC", &b"\x1b_"[..]),
        ("A11", "PM", &b"\x1b^"[..]),
        ("A11", "SOS", &b"\x1bX"[..]),
    ] {
        let mut bytes = opener.to_vec();
        bytes.extend_from_slice(b"payload\x1b\\Z");
        let three = three_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let cursors = three_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "{row_id} {name} terminated: mt {:?}@{:?} | rio {:?}@{:?} | wez {:?}@{:?}",
            three.mt[0].trim_end(),
            cursors.mt,
            three.rio[0].trim_end(),
            cursors.rio,
            three.wez[0].trim_end(),
            cursors.wez
        );
        assert_eq!(
            three.mt[0].trim_end(),
            "Z",
            "{name} payload leaked onto our screen — the string was not consumed"
        );
    }
}

/// **K7 — the unterminated case, which is where a real defect could live.** A string opened
/// and never closed swallows everything after it. That is correct behaviour, but only if
/// every engine does it: an engine that gives up and starts painting would show text a
/// program never meant to display, and one that swallows where others recover would look
/// hung.
#[test]
fn k7_unterminated_apc_pm_sos_swallow_the_rest() {
    for (name, opener) in
        [("APC", &b"\x1b_"[..]), ("PM", &b"\x1b^"[..]), ("SOS", &b"\x1bX"[..]), ("DCS", &b"\x1bP"[..])]
    {
        let mut bytes = opener.to_vec();
        bytes.extend_from_slice(b"payload with no terminator and then VISIBLE");
        let three = three_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "K7 {name} unterminated: mt {:?} | rio {:?} | wez {:?}",
            three.mt[0].trim_end(),
            three.rio[0].trim_end(),
            three.wez[0].trim_end()
        );
    }
}

/// **A10's payload half, at the boundary.** A DCS payload is capped in `mt-core`
/// (`DCS_PAYLOAD_LIMIT`); an APC one is not ours to cap, since `vte` never hands it over.
/// The probe that matters for a long-running session is whether a very long unterminated
/// string costs anything observable — and whether the engines still agree once it ends.
#[test]
fn a10_a_long_apc_string_still_ends_cleanly() {
    let mut bytes = b"\x1b_".to_vec();
    bytes.extend(std::iter::repeat(b'x').take(100_000));
    bytes.extend_from_slice(b"\x1b\\OK");
    let three = three_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
    println!(
        "A10 100k APC: mt {:?} | rio {:?} | wez {:?}",
        three.mt[0].trim_end(),
        three.rio[0].trim_end(),
        three.wez[0].trim_end()
    );
    assert_eq!(three.mt[0].trim_end(), "OK", "a long APC string left residue on our screen");
}

// ============================================================== D. tabs ===
// Pass 1 recorded D1–D5 as `FULL` and D3 as `PARTIAL`, all from reading `next_tab_stop` and
// the `'g'` arm. §6 of the matrix names tabs as a family with no differential witness at
// all. These are the cases where implementations classically part company.

/// A tab's landing column, read on all four engines. Cursor position is the whole
/// observable here — the grid says nothing, since HT paints nothing.
fn tab_landing(bytes: &[u8]) -> Four<(u16, u16)> {
    Four {
        mt: our_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
        rio: rio_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
        wez: wez_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
        qw: qw_cursor(bytes, SWEEP_COLS, SWEEP_ROWS),
    }
}

/// Positive control for the tab reader specifically: two different tab counts must land in
/// two different columns, on every engine. Without this, a reader pinned at column 0 would
/// report perfect agreement across the whole family.
#[test]
fn control_the_tab_reader_moves_with_the_tab_count() {
    let one = tab_landing(b"\t");
    let two = tab_landing(b"\t\t");
    for (name, a, b) in
        [("mt", one.mt, two.mt), ("rio", one.rio, two.rio), ("wez", one.wez, two.wez), ("qw", one.qw, two.qw)]
    {
        assert_ne!(a, b, "{name}: one tab and two tabs landed in the same column — reader is stuck");
    }
    assert_eq!(one.mt, (8, 0), "our first tab stop should be column 8");
}

/// **D1 — HT advances to the next stop**, at the ordinary places and the awkward ones.
#[test]
fn d1_ht_landing_columns_agree() {
    let cases: &[(&str, &[u8])] = &[
        ("from column 0", b"\t"),
        ("from mid-field", b"abc\t"),
        ("exactly on a stop", b"12345678\t"),
        ("two in a row", b"\t\t"),
        ("past the last stop", b"\t\t\t"),
        ("to the last column", b"\t\t\t\t"),
        ("beyond the last column", b"\t\t\t\t\t"),
    ];
    let mut divergent = Vec::new();
    for (name, bytes) in cases {
        let four = tab_landing(bytes);
        println!("D1 {name:>24}: mt {:?} rio {:?} wez {:?} qw {:?}", four.mt, four.rio, four.wez, four.qw);
        if four.mt != four.rio || four.mt != four.wez || four.mt != four.qw {
            divergent.push(format!("{name}: {four:?}"));
        }
    }
    assert!(divergent.is_empty(), "D1 tab landings diverged:\n  {}", divergent.join("\n  "));
}

/// **D1, the deferred-wrap interaction.** A tab arriving while `wrap_pending` is set is one
/// of the two classic tab divergences: the cursor is visually at the last column but
/// logically past it, and engines differ on whether HT cancels the pending wrap, wraps
/// first, or does nothing.
#[test]
fn d1_ht_at_the_deferred_wrap_column() {
    // 20 columns: fill the row exactly, which arms the deferred wrap, then tab.
    let filled = b"12345678901234567890";
    let mut bytes = filled.to_vec();
    bytes.push(b'\t');
    bytes.push(b'X');
    let cursors = tab_landing(&bytes);
    let rows = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
    println!("D1 HT at deferred wrap: cursors {cursors:?}");
    rows.report("D1 HT at deferred wrap — grid");

    // **DEFECT D1-a, fixed 2026-08-17 (row R3-01).** Until the fix, `term.rs`'s `'I'` arm and
    // `execute`'s HT both cleared `wrap_pending`, and this test asserted that measured state:
    // `mt` wrote `1234567890123456789X` with the caret at `(19, 0)`, destroying the `0` at
    // column 19 that all three oracles keep. HT no longer touches the flag, so `mt` is now
    // asserted in the same loop as the three witnesses — one expectation, no separate `mt`
    // arm left to drift away from them.
    for (name, row, cursor) in [
        ("mt", &rows.mt, cursors.mt),
        ("rio", &rows.rio, cursors.rio),
        ("wez", &rows.wez, cursors.wez),
        ("qw", &rows.qw, cursors.qw),
    ] {
        assert_eq!(row[0], "12345678901234567890", "{name} must keep the whole first row");
        assert_eq!(row[1], "X", "{name} must put the character on the next row");
        assert_eq!(cursor, (1, 1), "{name} caret lands after the wrapped character");
    }
}

/// **D1's hardest case — HT with no tab stops at all.** `CSI 3 g` clears every stop; where
/// does the next HT land? xterm and the DEC spec say the last column. An engine that
/// searches a stop table and falls off the end can land at column 0, not move at all, or
/// walk one column.
#[test]
fn d1_ht_with_no_stops_left() {
    let bytes = b"\x1b[3g\t";
    let four = tab_landing(bytes);
    println!("D1 HT with all stops cleared: mt {:?} rio {:?} wez {:?} qw {:?}", four.mt, four.rio, four.wez, four.qw);
    // And twice, in case the first one is a special case of "already at the end".
    let twice = tab_landing(b"\x1b[3g\t\t");
    println!("D1 HT twice, no stops:        mt {:?} rio {:?} wez {:?} qw {:?}", twice.mt, twice.rio, twice.wez, twice.qw);
    assert!(
        !four.ours_alone(),
        "three independent witnesses agree on where HT lands with no stops and we differ: {four:?}"
    );
}

/// **D2 — HTS sets a stop**, including one that is not on the default 8-column grid, and
/// **D3's Ps 0 half** — `CSI 0 g` clears the stop under the cursor and nothing else.
#[test]
fn d2_d3_hts_and_tbc_zero() {
    // Set a stop at column 3 (1-based 4), then tab to it from column 0.
    let set = tab_landing(b"\x1b[1;4H\x1bH\x1b[1;1H\t");
    println!("D2 HTS at col 3, then HT: mt {:?} rio {:?} wez {:?} qw {:?}", set.mt, set.rio, set.wez, set.qw);
    assert!(!set.ours_alone(), "HTS diverged from three agreeing witnesses: {set:?}");

    // Clear the default stop at column 8 with TBC 0 while sitting on it, then tab from 0:
    // the cursor should skip past 8 to the next surviving stop.
    let cleared = tab_landing(b"\x1b[1;9H\x1b[0g\x1b[1;1H\t");
    println!("D3 TBC 0 at col 8, then HT: mt {:?} rio {:?} wez {:?} qw {:?}", cleared.mt, cleared.rio, cleared.wez, cleared.qw);

    // **DEFECT D3-a, fixed 2026-08-17 (row R3-02).** This asserted `mt == (8, 0)`: `TBC 0`
    // was `tab_stops.retain(|&c| c != t.col)`, which could only remove an *explicit* `HTS`
    // stop, and column 8 was an implicit stop from the every-8 grid that was never in that
    // list — so nothing was removed and the stop survived a sequence sent to clear it.
    // `mt-core` now keeps the dense table the oracles do, where a default stop is an
    // ordinary bit and clears like any other.
    for (name, got) in
        [("mt", cleared.mt), ("rio", cleared.rio), ("wez", cleared.wez), ("qw", cleared.qw)]
    {
        assert_eq!(got, (16, 0), "{name} clears the default stop and tabs on to 16");
    }
}

/// **D3 — TBC parameters 1 and 2, the reason the row is `PARTIAL`.**
///
/// `mt-core` ignores Ps 1 and Ps 2 deliberately: they are vertical-tab senses (clear the
/// line tabulation stop / clear all line tabulation stops) and this terminal has no vertical
/// tab stops to clear. The question this pass must answer is whether *ignoring* them is what
/// the ecosystem does, or whether the oracles treat them as a horizontal clear — in which
/// case the row is a real divergence rather than a documented simplification.
///
/// The discriminating probe: clear with Ps 1 / Ps 2, then tab. If the stops survive, the
/// parameter was ignored.
#[test]
fn d3_tbc_one_and_two_are_ignored_by_everyone() {
    for ps in [1u16, 2] {
        let bytes = format!("\x1b[1;9H\x1b[{ps}g\x1b[1;1H\t").into_bytes();
        let four = tab_landing(&bytes);
        println!("D3 TBC {ps}, then HT from col 0: mt {:?} rio {:?} wez {:?} qw {:?}", four.mt, four.rio, four.wez, four.qw);
        assert_eq!(four.mt, (8, 0), "TBC {ps} should leave the horizontal stops alone on our side");
        assert!(
            !four.ours_alone(),
            "TBC {ps}: three independent witnesses agree against us — the row is a defect, \
             not a simplification: {four:?}"
        );
    }
}

/// **D4 — CHT forward tabs** and **D5 — CBT backward tabs**, at their boundaries: parameter
/// 0 (which must mean 1), a large parameter that runs off the end, and CBT at column 0 with
/// nowhere to go.
#[test]
fn d4_d5_cht_and_cbt_boundaries() {
    let cases: &[(&str, &[u8])] = &[
        ("CHT default", b"\x1b[I"),
        ("CHT 0", b"\x1b[0I"),
        ("CHT 1", b"\x1b[1I"),
        ("CHT 3", b"\x1b[3I"),
        ("CHT 99 (off the end)", b"\x1b[99I"),
        ("CBT from col 0", b"\x1b[Z"),
        ("CBT 0 from col 0", b"\x1b[0Z"),
        ("CBT from col 10", b"\x1b[1;11H\x1b[Z"),
        ("CBT 2 from col 19", b"\x1b[1;20H\x1b[2Z"),
        ("CBT 99 (off the front)", b"\x1b[1;20H\x1b[99Z"),
    ];
    let mut divergent = Vec::new();
    for (name, bytes) in cases {
        let four = tab_landing(bytes);
        println!("D4/D5 {name:>22}: mt {:?} rio {:?} wez {:?} qw {:?}", four.mt, four.rio, four.wez, four.qw);
        if four.ours_alone() {
            divergent.push(format!("{name}: {four:?}"));
        }
    }
    assert!(
        divergent.is_empty(),
        "CHT/CBT: three independent witnesses agree against us:\n  {}",
        divergent.join("\n  ")
    );
}

/// **Tab stops after a resize**, the case no single-width probe reaches. A narrower screen
/// must not leave stops beyond its last column reachable, and a wider one is where an engine
/// that stores stops as a fixed-width bitmap silently loses them.
#[test]
fn d_tab_stops_survive_a_resize() {
    let mut term = Term::new(SWEEP_COLS, SWEEP_ROWS);
    term.advance(b"\t", 0);
    assert_eq!(term.cursor(), (8, 0), "baseline stop at 8");
    term.resize(40, SWEEP_ROWS);
    term.advance(b"\r\t\t\t\t", 0);
    let wide = term.cursor();
    term.resize(SWEEP_COLS, SWEEP_ROWS);
    term.advance(b"\r\t", 0);
    let narrow = term.cursor();
    println!("D tab stops after 20→40→20: at 40 cols {wide:?}, back at 20 cols {narrow:?}");
    assert_eq!(wide.0, 32, "the widened screen should have stops every 8 columns out to 32");
    assert_eq!(narrow, (8, 0), "the first stop must survive a shrink");
}

/// **The structural question behind D1–D5**, which the landing-column cases above only
/// glance at: *how is the stop table modelled?*
///
/// `mt-core` keeps a **sparse list of explicit `HTS` stops plus an implicit every-8 grid**
/// (`tab_stops: Vec<u16>` + `tab_defaults_cleared`), and `next_tab_stop` prefers *any*
/// explicit stop ahead of the cursor over a nearer implicit one. The oracles keep a **dense
/// bitmap initialised to every-8**, where an added stop is simply another bit.
///
/// The two models agree whenever an added stop happens to be nearer than the default —
/// which is why `d2_d3_hts_and_tbc_zero`'s column-3 case passes. They part company as soon
/// as it is not. This probe is the discriminating one, and it is separate from the landing
/// cases so a failure names the model rather than a column number.
#[test]
fn d2_an_hts_stop_beyond_the_first_default_stop() {
    // A stop at column 12, with the default stop at 8 still standing in front of it.
    let bytes = b"\x1b[1;13H\x1bH\x1b[1;1H\t";
    let four = tab_landing(bytes);
    println!("D2 HTS at col 12, then HT from col 0: mt {:?} rio {:?} wez {:?} qw {:?}", four.mt, four.rio, four.wez, four.qw);

    // **DEFECT D2-a, fixed 2026-08-17 (row R3-02).** This asserted `mt == (12, 0)` — an
    // explicit stop outranking a nearer default — against the three lineages' `(8, 0)`.
    // `mt-core` now keeps the same dense table they do, so all four are asserted together.
    for (name, got) in [("mt", four.mt), ("rio", four.rio), ("wez", four.wez), ("qw", four.qw)] {
        assert_eq!(got, (8, 0), "{name} honours the surviving default stop at 8");
    }
}

/// **D5's mirror of the same question.** `CBT` reads the table backwards, so a sparse model
/// that prefers explicit stops diverges here too — and in the opposite direction, which is
/// worth measuring separately rather than assuming it follows.
#[test]
fn d5_cbt_across_an_hts_stop_and_a_default() {
    let bytes = b"\x1b[1;5H\x1bH\x1b[1;20H\x1b[Z";
    let four = tab_landing(bytes);
    println!("D5 HTS at col 4, CBT from col 19: mt {:?} rio {:?} wez {:?} qw {:?}", four.mt, four.rio, four.wez, four.qw);

    // **DEFECT D5-a, fixed 2026-08-17 (row R3-02) — it was the worst of the family.** This
    // asserted `mt == (4, 0)`: backwards, the sparse model skipped *two* surviving default
    // stops (16 and 8) to reach the single explicit one at 4, where forwards (D2-a) it
    // skipped one. Same root cause, and the dense table closes both.
    for (name, got) in [("mt", four.mt), ("rio", four.rio), ("wez", four.wez), ("qw", four.qw)] {
        assert_eq!(got, (16, 0), "{name} stops at the nearest default going back");
    }
}

/// **D3's other half — `TBC 3` then `HTS`**, the path `tabs(1)` actually takes to install a
/// custom stop table. This one is expected to work on our side (`tab_defaults_cleared` is
/// exactly the bit that makes it work), and measuring it matters because it is the common
/// path: if it were broken the severity of the whole family would change.
#[test]
fn d3_clear_all_then_set_custom_stops() {
    // Clear everything, put stops at columns 4 and 10, then walk them from column 0.
    let install = b"\x1b[3g\x1b[1;5H\x1bH\x1b[1;11H\x1bH\x1b[1;1H";
    for (name, tabs) in [("one tab", &b"\t"[..]), ("two tabs", &b"\t\t"[..]), ("three tabs", &b"\t\t\t"[..])] {
        let mut bytes = install.to_vec();
        bytes.extend_from_slice(tabs);
        let four = tab_landing(&bytes);
        println!("D3 custom table, {name:>10}: mt {:?} rio {:?} wez {:?} qw {:?}", four.mt, four.rio, four.wez, four.qw);
        assert!(!four.ours_alone(), "the custom-stop path diverged at {name}: {four:?}");
    }
}

// ======================================================= E. editing ops ===
// Thirteen `FULL` rows and one `PARTIAL`, none individually witnessed by `oracle.rs` — §6 of
// the matrix names "editing primitives individually (E1–E7)" as an unwitnessed set. Clause 7
// asks for parameter boundaries, defaults, invalid values and reset behaviour, so every
// primitive below is asked for `0`, its default, a value that runs off the end, and a
// position against a margin or a scroll region.

/// A canvas with a recognisable pattern, so a shift by one column or one row is legible in
/// the failure message rather than hidden in a field of blanks.
const CANVAS: &[u8] = b"ABCDEFGHIJ\r\nabcdefghij\r\nKLMNOPQRST\r\nklmnopqrst\r\n0123456789";

/// The whole visible grid after `CANVAS` and then `bytes`, on four engines.
fn edit_case(bytes: &[u8]) -> Four<Vec<String>> {
    let mut all = CANVAS.to_vec();
    all.extend_from_slice(bytes);
    four_rows(&all, SWEEP_COLS, SWEEP_ROWS)
}

/// Positive control for the editing reader. Without the first half every "they agree" below
/// could be four engines agreeing on an empty screen; without the second, on an unmodified
/// one.
#[test]
fn control_the_editing_reader_sees_the_canvas_and_a_change() {
    let untouched = edit_case(b"");
    assert_eq!(untouched.mt[0], "ABCDEFGHIJ", "the canvas is not reaching our grid");
    for (name, rows) in [("rio", &untouched.rio), ("wez", &untouched.wez), ("qw", &untouched.qw)] {
        assert_eq!(rows[0], "ABCDEFGHIJ", "the canvas is not reaching {name}");
    }
    let erased = edit_case(b"\x1b[1;1H\x1b[2K");
    assert_ne!(erased.mt[0], untouched.mt[0], "the editing reader cannot see an erase");
}

/// Runs a table of cases and separates two outcomes that must never be confused: cases where
/// the three independent witnesses agree and we differ (a finding about us), and cases where
/// the witnesses split (an oracle disagreement, printed but not charged to us).
fn report_sweep(family: &str, cases: &[(&str, &[u8])]) {
    let mut ours_alone = Vec::new();
    for (name, bytes) in cases {
        let four = edit_case(bytes);
        if four.ours_alone() {
            ours_alone.push(format!("{family} {name}\n      mt  {:?}\n      all {:?}", four.mt, four.rio));
        } else if four.rio != four.wez || four.wez != four.qw {
            println!(
                "{family} {name}: WITNESSES SPLIT\n    mt  {:?}\n    rio {:?}\n    wez {:?}\n    qw  {:?}",
                four.mt, four.rio, four.wez, four.qw
            );
        }
    }
    assert!(
        ours_alone.is_empty(),
        "{family}: three independent witnesses agree against us in {} case(s):\n    {}",
        ours_alone.len(),
        ours_alone.join("\n    ")
    );
}

/// **E1 ICH, E2 DCH, E3 ECH** — the in-row primitives, at every boundary clause 7 names.
#[test]
fn e1_e2_e3_in_row_primitives() {
    report_sweep("E1/E2/E3", &[
        ("ICH default", b"\x1b[1;3H\x1b[@"),
        ("ICH 0 (means 1)", b"\x1b[1;3H\x1b[0@"),
        ("ICH 3", b"\x1b[1;3H\x1b[3@"),
        ("ICH past the row", b"\x1b[1;3H\x1b[99@"),
        ("ICH at the last column", b"\x1b[1;20H\x1b[3@"),
        ("DCH default", b"\x1b[1;3H\x1b[P"),
        ("DCH 0 (means 1)", b"\x1b[1;3H\x1b[0P"),
        ("DCH 5", b"\x1b[1;3H\x1b[5P"),
        ("DCH past the row", b"\x1b[1;3H\x1b[99P"),
        ("DCH at the last column", b"\x1b[1;20H\x1b[3P"),
        ("ECH default", b"\x1b[1;3H\x1b[X"),
        ("ECH 0 (means 1)", b"\x1b[1;3H\x1b[0X"),
        ("ECH 4", b"\x1b[1;3H\x1b[4X"),
        ("ECH past the row", b"\x1b[1;3H\x1b[99X"),
        ("ECH at the last column", b"\x1b[1;20H\x1b[9X"),
    ]);
}

/// **E4 IL, E5 DL** — the line primitives, including the case the matrix claims is
/// region-clamped and the one that tests whether the clamp holds when the cursor sits
/// *outside* the region, where implementations classically differ.
#[test]
fn e4_e5_line_primitives() {
    report_sweep("E4/E5", &[
        ("IL default", b"\x1b[2;1H\x1b[L"),
        ("IL 0 (means 1)", b"\x1b[2;1H\x1b[0L"),
        ("IL 2", b"\x1b[2;1H\x1b[2L"),
        ("IL past the screen", b"\x1b[2;1H\x1b[99L"),
        ("IL on the last row", b"\x1b[6;1H\x1b[2L"),
        ("IL keeps the column", b"\x1b[2;5H\x1b[L"),
        ("DL default", b"\x1b[2;1H\x1b[M"),
        ("DL 0 (means 1)", b"\x1b[2;1H\x1b[0M"),
        ("DL 3", b"\x1b[2;1H\x1b[3M"),
        ("DL past the screen", b"\x1b[2;1H\x1b[99M"),
        ("DL on the last row", b"\x1b[6;1H\x1b[2M"),
        ("IL inside a region", b"\x1b[2;4r\x1b[3;1H\x1b[L"),
        ("DL inside a region", b"\x1b[2;4r\x1b[3;1H\x1b[M"),
        ("IL with the cursor above the region", b"\x1b[3;5r\x1b[1;1H\x1b[L"),
        ("DL with the cursor above the region", b"\x1b[3;5r\x1b[1;1H\x1b[M"),
        ("IL with the cursor below the region", b"\x1b[2;3r\x1b[5;1H\x1b[L"),
        ("DL with the cursor below the region", b"\x1b[2;3r\x1b[5;1H\x1b[M"),
    ]);
}

/// **E6 SU, E7 SD** — scrolling, with and without a region, at their boundaries.
#[test]
fn e6_e7_scroll_up_and_down() {
    report_sweep("E6/E7", &[
        ("SU default", b"\x1b[S"),
        ("SU 0 (means 1)", b"\x1b[0S"),
        ("SU 3", b"\x1b[3S"),
        ("SU past the screen", b"\x1b[99S"),
        ("SD default", b"\x1b[T"),
        ("SD 0 (means 1)", b"\x1b[0T"),
        ("SD 3", b"\x1b[3T"),
        ("SD past the screen", b"\x1b[99T"),
        ("SU inside a region", b"\x1b[2;4r\x1b[S"),
        ("SD inside a region", b"\x1b[2;4r\x1b[T"),
        ("SU 99 inside a region", b"\x1b[2;4r\x1b[99S"),
        ("SD 99 inside a region", b"\x1b[2;4r\x1b[99T"),
        ("SU with a one-row region", b"\x1b[3;3r\x1b[S"),
    ]);
}

/// **E8 ED, E10 EL**, every parameter including the invalid ones. E9's scrollback half is a
/// separate test, since the engines spell history differently.
#[test]
fn e8_e10_erase_in_display_and_line() {
    report_sweep("E8/E10", &[
        ("ED default (0)", b"\x1b[3;5H\x1b[J"),
        ("ED 0", b"\x1b[3;5H\x1b[0J"),
        ("ED 1", b"\x1b[3;5H\x1b[1J"),
        ("ED 2", b"\x1b[3;5H\x1b[2J"),
        ("ED 4 (invalid)", b"\x1b[3;5H\x1b[4J"),
        ("ED 0 at the home cell", b"\x1b[1;1H\x1b[0J"),
        ("ED 1 at the last cell", b"\x1b[6;20H\x1b[1J"),
        ("EL default (0)", b"\x1b[3;5H\x1b[K"),
        ("EL 0", b"\x1b[3;5H\x1b[0K"),
        ("EL 1", b"\x1b[3;5H\x1b[1K"),
        ("EL 2", b"\x1b[3;5H\x1b[2K"),
        ("EL 4 (invalid)", b"\x1b[3;5H\x1b[4K"),
        ("EL 0 at column 0", b"\x1b[3;1H\x1b[0K"),
        ("EL 1 at the last column", b"\x1b[3;20H\x1b[1K"),
    ]);
}

/// **E12 REP**, whose whole risk is *what* it repeats. The matrix says it repeats
/// `last_printed` through `print_char`, so wrap and wide behave identically — the cases that
/// test that claim are a repeat with no prior character, one after a control, one after a
/// cursor move, one after a wide character, and one that runs off the row.
#[test]
fn e12_rep_boundaries() {
    report_sweep("E12", &[
        ("REP with no prior print", b"\x1b[2J\x1b[1;1H\x1b[3b"),
        ("REP default", b"\x1b[6;1HZ\x1b[b"),
        ("REP 0 (means 1)", b"\x1b[6;1HZ\x1b[0b"),
        ("REP 5", b"\x1b[6;1HZ\x1b[5b"),
        ("REP past the row", b"\x1b[6;1HZ\x1b[99b"),
        ("REP after a control", b"\x1b[6;1HZ\r\x1b[3b"),
        ("REP after a CUP", b"\x1b[6;1HZ\x1b[6;5H\x1b[3b"),
        ("REP after a wide char", "\x1b[6;1H世\x1b[3b".as_bytes()),
        ("REP after SGR", b"\x1b[6;1HZ\x1b[31m\x1b[3b"),
    ]);
}

/// **E13 IRM insert mode**, including the two interactions the matrix claims elsewhere: a
/// wide character at the last column, and the deferred wrap.
#[test]
fn e13_insert_mode() {
    report_sweep("E13", &[
        ("IRM off (baseline)", b"\x1b[4l\x1b[1;3HXY"),
        ("IRM on", b"\x1b[4h\x1b[1;3HXY"),
        ("IRM on at column 0", b"\x1b[4h\x1b[1;1HXY"),
        ("IRM on at the last column", b"\x1b[4h\x1b[1;20HXY"),
        ("IRM on then off", b"\x1b[4h\x1b[1;3HX\x1b[4lY"),
        ("IRM on with a wide char", "\x1b[4h\x1b[1;3H世".as_bytes()),
        ("IRM on with a wide char at the last column", "\x1b[4h\x1b[1;20H世".as_bytes()),
    ]);
}

/// **A limit of the fourth reader, measured rather than assumed.**
///
/// `qwertty`'s `dump_string` does not emit the spacer cell that follows a wide character;
/// the other three engines are read cell by cell and do. So on any case containing a wide
/// character the fourth column differs for a reason that is about the *reader*, not the
/// engine — and a three-witness consensus can never form there.
///
/// That matters in the unsafe direction: `ours_alone()` requires all three witnesses to
/// agree, so a spurious qwertty difference can **hide** a real defect of ours behind a false
/// "the witnesses split". Every wide-character verdict in `SEMANTIC-CORRECTNESS.md`
/// therefore falls back to two witnesses (rio + wezterm) and says so.
#[test]
fn control_the_qwertty_reader_drops_the_wide_char_spacer() {
    let four = four_rows("世X".as_bytes(), SWEEP_COLS, SWEEP_ROWS);
    four.report("wide-char spacer");
    assert_eq!(four.mt[0], "世 X", "we spell the spacer as a space");
    assert_eq!(four.rio[0], "世 X", "so does rio");
    assert_eq!(four.wez[0], "世 X", "so does wezterm");
    assert_eq!(four.qw[0], "世X", "qwertty's dump omits it — a reader artifact, not an engine one");
}

/// **E11 — EL 0 at the deferred-wrap column.** The matrix records this as already matched to
/// the ecosystem after measurement, with an `oracle.rs` test naming rio. It is re-measured
/// here against the **third** lineage, which that test never asked.
#[test]
fn e11_erase_right_at_the_deferred_wrap_column() {
    let bytes = b"12345678901234567890\x1b[K";
    let four = four_rows(bytes, SWEEP_COLS, SWEEP_ROWS);
    four.report("E11 EL 0 with the wrap armed");
    assert!(
        !four.ours_alone(),
        "E11 was aligned to rio and wezterm; the third lineage disagrees with that \
         alignment: {four:?}"
    );
}

/// **E9 — ED 3 clears scrollback only.** Read through each engine's own history count rather
/// than the visible grid, since that is the state the row is about.
#[test]
fn e9_ed3_clears_history_and_keeps_the_screen() {
    let fill = b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n9\r\n10";

    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(fill, 0);
    let screen_before = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);
    let history_before = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);
    ours.advance(b"\x1b[3J", 0);
    let history_after = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);
    let screen_after = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, fill);
    let rio_before = rio.grid.history_size();
    parser.advance(&mut rio, b"\x1b[3J");
    let rio_after = rio.grid.history_size();
    let rio_screen = rio_rows_of(&rio, SWEEP_COLS, SWEEP_ROWS);

    println!("E9 history before→after: mt {history_before}→{history_after}, rio {rio_before}→{rio_after}");
    assert!(history_before > 0 && rio_before > 0, "the fill produced no history — the reader is blind");
    assert_eq!(history_after, 0, "ED 3 must drop our history");
    assert_eq!(rio_after, 0, "ED 3 must drop rio's history");
    assert_eq!(screen_before, screen_after, "ED 3 must not touch the visible screen");
    assert_eq!(screen_after, rio_screen, "the visible screen must survive identically");
}

/// **E14 — protected areas.** The matrix calls this `PARTIAL`: `?J` / `?K` are accepted but
/// aliased to the ordinary erase, and no DECSCA attribute exists. Pass 1 records that as a
/// documented approximation.
///
/// Whether it is an *observable* divergence turns on something Pass 1 never measured: does
/// any oracle actually enforce protection? If none does, the approximation is the
/// ecosystem's behaviour and E14 is `INTENTIONALLY_DIFFERENT` at worst. If one does, a
/// program using DECSCA sees protected text erased here and kept there — a real defect.
///
/// **One does — qwertty — and the answer was measured, so this now asserts rather than
/// reports.** All four readings, `\e[1"qPROT\e[0"qXXXX\e[1;1H\e[?2K` over `CANVAS`:
/// ours `""`, rio `"PROTXXXXIJ"`, wezterm `"PROTXXXXIJ"`, qwertty `"PROT"`. Ours was the only
/// engine that *destroyed* the protected text — the aliasing turned a sequence meant to spare
/// it into a total erase, and a form-entry program lost its template.
///
/// **Session R3c closed R3-08 on decision D-03 branch (a): stop the aliasing.** So the target
/// is "no erase occurs", not "protection enforced" — rio and wezterm ignore `?J`/`?K` outright,
/// that is the majority Alex chose, and it is what our own DA1 already promises by omitting
/// parameter 6. Real DECSCA (qwertty's answer) stays an R7-02 candidate; this test is written
/// so that implementing it later reddens **this** assertion and nothing else, which is the
/// signal that wants to exist on the day someone tries.
#[test]
fn e14_decsel_is_ignored_because_protection_is_not_modelled() {
    // Mark `PROT` protected, leave `XXXX` unprotected, then selectively erase the line.
    let bytes = b"\x1b[1;1H\x1b[1\"qPROT\x1b[0\"qXXXX\x1b[1;1H\x1b[?2K";
    let four = edit_case(bytes);
    four.report("E14 DECSCA + DECSEL ?2K — protected text survives iff protection is modelled");
    assert_eq!(
        four.mt[0], "PROTXXXXIJ",
        "R3-08 branch (a): `?2K` must erase nothing at all. Read `\"\"` — the whole line, \
         protected text included — while the aliasing stood"
    );
    assert_eq!(four.mt[0], four.rio[0], "rio ignores DECSEL; we now agree with it");
    assert_eq!(four.mt[0], four.wez[0], "and with wezterm, which is the majority D-03 followed");
    assert_eq!(
        four.qw[0], "PROT",
        "qwertty is the one engine that models protection — the R7-02 capability, not this row"
    );

    // The control, and it is the whole reason a no-op is safe to assert: the *unprotected*
    // erase still erases. Without it this test would pass on a terminal that had stopped
    // implementing EL altogether.
    let unprotected = edit_case(b"\x1b[1;1HPROTXXXX\x1b[1;1H\x1b[2K");
    println!("E14 the same erase with no DECSCA at all: mt {:?}", unprotected.mt[0]);
    assert_eq!(unprotected.mt[0], "", "the standard `\\e[2K` must still clear the line");
}

// ================================================= I. device queries ===
// Replies, not grids. §6 of the matrix names "device query replies beyond the mode probes"
// as unwitnessed. The grading rule differs from every other family here: **an identity reply
// is supposed to differ between engines**, so DA1/DA2/XTVERSION are graded on shape and
// truthfulness rather than on byte equality, and only the positional and status replies
// (CPR, DSR, DECRQM) are compared literally.

/// Prints what three engines answered, for the rows where the answer is an identity.
fn report_replies(label: &str, bytes: &[u8]) -> Three<Vec<u8>> {
    let three = three_replies(bytes);
    println!(
        "{label}\n  mt  {:?}\n  rio {:?}\n  wez {:?}",
        show(&three.mt),
        show(&three.rio),
        show(&three.wez)
    );
    three
}

/// **I4 DSR 5, I5 DSR 6 / CPR, I6 DECXCPR** — the replies that carry *state* rather than an
/// identity, so they can be compared byte for byte and must be.
#[test]
fn i4_i5_positional_replies_are_byte_identical() {
    // DSR 5: a fixed "terminal ok".
    let dsr = report_replies("I4 DSR 5", b"\x1b[5n");
    assert_eq!(dsr.mt, b"\x1b[0n", "DSR 5 must answer 'ready'");
    assert_eq!(dsr.mt, dsr.rio, "DSR 5 is a fixed status — rio must match");
    assert_eq!(dsr.mt, dsr.wez, "DSR 5 is a fixed status — wezterm must match");

    // CPR from several positions, including the origin and the far corner.
    for (name, bytes, want) in [
        ("home", &b"\x1b[1;1H\x1b[6n"[..], &b"\x1b[1;1R"[..]),
        ("middle", &b"\x1b[3;5H\x1b[6n"[..], &b"\x1b[3;5R"[..]),
        ("last cell", &b"\x1b[6;20H\x1b[6n"[..], &b"\x1b[6;20R"[..]),
        ("after CUP past the end", &b"\x1b[99;99H\x1b[6n"[..], &b"\x1b[6;20R"[..]),
    ] {
        let three = three_replies(bytes);
        assert_eq!(three.mt, want, "I5 CPR {name}: ours");
        assert_eq!(three.rio, want, "I5 CPR {name}: rio");
        assert_eq!(three.wez, want, "I5 CPR {name}: wezterm");
    }
}

/// **I5's real question — C14: does CPR report the deferred column?** The matrix claims it
/// reports the column the cursor still sits on, "the behaviour `readline` needs". That is
/// exactly the state D1-a showed us mishandling for tabs, so it is worth a literal witness.
#[test]
fn i5_c14_cpr_at_the_deferred_wrap_column() {
    let bytes = b"12345678901234567890\x1b[6n";
    let three = report_replies("I5/C14 CPR with the wrap armed (20 cols)", bytes);
    assert_eq!(three.mt, b"\x1b[1;20R", "we must report the column the caret still occupies");
    assert_eq!(three.rio, three.mt, "rio must agree");
    assert_eq!(three.wez, three.mt, "wezterm must agree");
}

/// **I6 DECXCPR** (`CSI ? 6 n`) — the private form, which carries a page number. Pass 1
/// records every oracle cell as UNKNOWN, so this measures whether they answer at all.
#[test]
fn i6_decxcpr_private_cursor_report() {
    let three = report_replies("I6 DECXCPR \\e[?6n from row 2 col 3", b"\x1b[2;3H\x1b[?6n");
    assert_eq!(three.mt, b"\x1b[?2;3;1R", "ours carries row, column and page");
    // Recorded, not required: whether the oracles implement the private form at all.
    println!(
        "I6 oracle support: rio {}, wezterm {}",
        if three.rio.is_empty() { "silent" } else { "answers" },
        if three.wez.is_empty() { "silent" } else { "answers" }
    );
}

/// **I1 DA1, I2 DA2** — identity replies. Graded on *shape and truthfulness*, never on byte
/// equality: three engines are supposed to answer three different identities, and a test
/// that demanded they match would mark all of them wrong.
///
/// The truthfulness half is the one that matters. DA1's parameters are a capability claim,
/// and a terminal that claims a capability it does not have breaks the programs that believe
/// it — the matrix records that MetalTerm deliberately omits `4` (sixel) because K3/N1 say
/// sixel is not implemented. That consistency is what is checked here.
#[test]
fn i1_i2_device_attributes_are_well_formed_and_truthful() {
    let da1 = report_replies("I1 DA1 \\e[c", b"\x1b[c");
    for (name, reply) in [("mt", &da1.mt), ("rio", &da1.rio), ("wez", &da1.wez)] {
        assert!(!reply.is_empty(), "{name} did not answer DA1 at all");
        assert!(reply.starts_with(b"\x1b[?"), "{name}'s DA1 is not a private CSI: {:?}", show(reply));
        assert!(reply.ends_with(b"c"), "{name}'s DA1 does not end in 'c': {:?}", show(reply));
    }
    // Truthfulness: we must not advertise sixel (`4`) while K3/N1 record it as absent.
    let ours = String::from_utf8_lossy(&da1.mt).to_string();
    let params: Vec<&str> = ours
        .trim_start_matches("\x1b[?")
        .trim_end_matches('c')
        .split(';')
        .collect();
    assert!(!params.contains(&"4"), "DA1 advertises sixel (4) that N1 records as unimplemented");
    assert!(params.contains(&"62"), "DA1 should claim a VT220-class level: {ours:?}");

    // DA2 and DA1 must not be confused with each other; both are `c`-final.
    let da2 = report_replies("I2 DA2 \\e[>c", b"\x1b[>c");
    assert!(!da2.mt.is_empty() && da2.mt.ends_with(b"c"), "DA2 must answer");
    assert_ne!(da2.mt, da1.mt, "DA2 must not repeat DA1's answer");
    assert!(da2.mt.starts_with(b"\x1b[>"), "DA2 must use the secondary form: {:?}", show(&da2.mt));

    // I3 DA3 is a `NO` row; recorded here because the probe is free and confirms silence
    // rather than a malformed answer.
    let da3 = report_replies("I3 DA3 \\e[=c (a NO row)", b"\x1b[=c");
    assert!(da3.mt.is_empty(), "we should stay silent on DA3, not answer badly");
}

/// **I7 XTVERSION** — a DCS-framed identity. Same grading rule; what is checked is that the
/// framing is well formed, since a malformed DCS reply can leave a client's parser stuck.
#[test]
fn i7_xtversion_is_a_well_formed_dcs() {
    let three = report_replies("I7 XTVERSION \\e[>q", b"\x1b[>q");
    assert!(!three.mt.is_empty(), "we must answer XTVERSION");
    assert!(three.mt.starts_with(b"\x1bP>|"), "XTVERSION must open with DCS >| : {:?}", show(&three.mt));
    assert!(three.mt.ends_with(b"\x1b\\"), "XTVERSION must close with ST: {:?}", show(&three.mt));
}

/// **I8 / K1 XTGETTCAP** — `PARTIAL` in the matrix: three capability names answered, `TN`
/// deliberately refused, everything else refused. The correctness question is not *how many*
/// names are answered but whether a refusal is **well formed**: XTGETTCAP's protocol says a
/// failed request is `DCS 0 + r ... ST` and a successful one `DCS 1 + r ... ST`, and a client
/// that gets silence where it expects one of those waits.
#[test]
fn i8_k1_xtgettcap_answers_and_refusals_are_well_formed() {
    // `Co` = number of colours, hex-encoded as `436f`.
    let known = report_replies("I8 XTGETTCAP Co (known)", b"\x1bP+q436f\x1b\\");
    assert!(known.mt.starts_with(b"\x1bP1+r"), "a known capability must answer DCS 1+r: {:?}", show(&known.mt));
    assert!(known.mt.ends_with(b"\x1b\\"), "and close with ST: {:?}", show(&known.mt));

    // `TN` = terminal name, hex `544e` — deliberately refused per the matrix.
    let refused = report_replies("I8 XTGETTCAP TN (deliberately refused)", b"\x1bP+q544e\x1b\\");
    assert!(
        !refused.mt.is_empty(),
        "a deliberate refusal must still be a reply — silence hangs a client that waits"
    );
    assert!(refused.mt.starts_with(b"\x1bP0+r"), "a refusal must be DCS 0+r: {:?}", show(&refused.mt));

    // A name no engine has, hex for `zz`.
    let unknown = report_replies("I8 XTGETTCAP zz (unknown)", b"\x1bP+q7a7a\x1b\\");
    assert!(unknown.mt.starts_with(b"\x1bP0+r"), "an unknown capability must be refused, not ignored");

    // Malformed payload: odd-length hex. The reply may be anything, but it must not hang or
    // leak the payload onto the screen.
    let malformed = report_replies("I8 XTGETTCAP malformed (odd hex)", b"\x1bP+q436\x1b\\");
    println!("I8 malformed accepted without panic; ours {:?}", show(&malformed.mt));
}

/// **I9 / K2 DECRQSS** — same shape of question. Three settings answered, the rest given an
/// explicit refusal. DECRQSS's protocol is `DCS 1 $ r ... ST` for a valid request and
/// `DCS 0 $ r ST` for an invalid one, and the matrix says the refusal is explicit rather
/// than silent. That claim is checked, not assumed.
#[test]
fn i9_k2_decrqss_answers_and_refusals_are_well_formed() {
    for (name, request, want_ok) in [
        ("DECSTBM (r)", &b"\x1bP$qr\x1b\\"[..], true),
        ("SGR (m)", &b"\x1bP$qm\x1b\\"[..], true),
        ("DECSCUSR ( q)", &b"\x1bP$q q\x1b\\"[..], true),
        ("DECSLRM (s) — refused by design", &b"\x1bP$qs\x1b\\"[..], false),
        ("DECSCL (\"p) — refused by design", &b"\x1bP$q\"p\x1b\\"[..], false),
        ("nonsense (Zz)", &b"\x1bP$qZz\x1b\\"[..], false),
    ] {
        let three = report_replies(&format!("I9 DECRQSS {name}"), request);
        assert!(!three.mt.is_empty(), "I9 {name}: silence hangs a client that waits for a reply");
        let prefix: &[u8] = if want_ok { b"\x1bP1$r" } else { b"\x1bP0$r" };
        assert!(
            three.mt.starts_with(prefix),
            "I9 {name}: expected {:?}, got {:?}",
            show(prefix),
            show(&three.mt)
        );
        assert!(three.mt.ends_with(b"\x1b\\"), "I9 {name}: must close with ST");
    }
}

/// **I9's substance, not just its framing.** A DECRQSS answer that is well formed but
/// *reports the wrong setting* is worse than a refusal, because the client believes it.
/// These three read back a setting the probe itself has just established.
#[test]
fn i9_decrqss_reports_the_setting_that_was_actually_set() {
    let stbm = our_reply(b"\x1b[2;5r\x1bP$qr\x1b\\");
    assert_eq!(stbm, b"\x1bP1$r2;5r\x1b\\", "DECSTBM must read back the region that was set");

    let cusr = our_reply(b"\x1b[4 q\x1bP$q q\x1b\\");
    assert_eq!(cusr, b"\x1bP1$r4 q\x1b\\", "DECSCUSR must read back the shape that was set");
}

/// **I9's colour half — a defect no oracle can witness, so it is graded against the
/// specification and against MetalTerm's own design.**
///
/// DECRQSS SGR is a *round trip*: xterm's `ctlseqs` defines the answer as the SGR parameters
/// in effect, and the only useful thing a client can do with it is replay them. So the
/// answer has to be replayable **into the same state**.
///
/// It is not, for indexed colours: `SGR 31` comes back as `38;2;R;G;B` resolved through the
/// current theme. Replaying that pins the cell to a literal RGB triple, and MetalTerm's own
/// G16 design — the `DEFAULT_FG` flag that lets a live theme change retint theme-coloured
/// cells — depends on the distinction the readback has just destroyed.
///
/// Neither oracle can witness this: rio does not implement DECRQSS at all and wezterm
/// refuses `m`. The finding rests on the specification and on internal consistency.
///
/// **Fixed 2026-08-17 (R3-05)**, hence the rename from
/// `i9_decrqss_sgr_readback_loses_the_indexed_colour`: the old name asserted the defect.
#[test]
fn i9_decrqss_sgr_readback_keeps_the_indexed_colour() {
    let body = |bytes: &[u8]| {
        let reply = our_reply(bytes);
        assert!(reply.starts_with(b"\x1bP1$r") && reply.ends_with(b"m\x1b\\"), "not an SGR readback: {:?}", show(&reply));
        String::from_utf8_lossy(&reply[5..reply.len() - 3]).to_string()
    };

    let indexed = body(b"\x1b[1;31m\x1bP$qm\x1b\\");
    let cube = body(b"\x1b[38;5;9m\x1bP$qm\x1b\\");
    let truecolour = body(b"\x1b[38;2;1;2;3m\x1bP$qm\x1b\\");
    let default = body(b"\x1b[39m\x1bP$qm\x1b\\");
    println!(
        "I9 SGR readback:\n  \\e[1;31m      -> {indexed:?}\n  \\e[38;5;9m    -> {cube:?}\n  \
         \\e[38;2;1;2;3m -> {truecolour:?}\n  \\e[39m        -> {default:?}"
    );

    // The parts that were already right, pinned so they cannot regress with the fix.
    assert!(indexed.split(';').any(|p| p == "1"), "bold must survive the round trip: {indexed:?}");
    assert!(indexed.starts_with('0'), "the answer should open with a reset: {indexed:?}");
    assert_eq!(truecolour, "0;38;2;1;2;3", "an SGR that really was truecolour round-trips exactly");
    assert_eq!(default, "0", "a default foreground reports nothing at all");

    // **DEFECT I9-a, fixed 2026-08-17 (R3-05).** `31` was reported as a theme-resolved RGB
    // triple: the assertions here were `!indexed.split(';').any(|p| p == "31")` together with
    // `indexed.contains("38;2;")`, and `!cube.contains("38;5;")` for the cube half. Both now
    // assert the round trip instead — the pen remembers which SGR chose the colour.
    //
    // No runtime witness exists either way (rio has no DECRQSS, wezterm refuses `m`), so what
    // this test now enforces is xterm's `ctlseqs` plus internal consistency: whatever comes
    // back must reproduce the state it describes, which a literal triple does not.
    assert_eq!(indexed, "0;1;31", "SGR 31 must come back as 31: {indexed:?}");
    assert_eq!(cube, "0;38;5;9", "SGR 38;5;9 must come back as 38;5;9, not as 91: {cube:?}");

    // The replay half of "round trip", asserted rather than argued: feeding the answer back
    // must reproduce the answer. A report that resolved the index would pass the two
    // assertions above and fail this one the moment the palette moved beneath it.
    let replayed = body(format!("\x1b[{indexed}m\x1bP$qm\x1b\\").as_bytes());
    assert_eq!(replayed, indexed, "the answer must be replayable into the same state");
}

/// What a DECRQM answer says, with each state's two spellings folded together — wezterm
/// answers `3` ("permanently set") where the others say `1`, and `4` where they say `2`, so
/// comparing reply bytes would call one state in two words a divergence. `Unrecognized`
/// (status `0`) stays apart from both: it is an engine honestly saying it does not implement
/// the mode. `Silent` is worse than either — a program that probes and waits gets nothing.
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum ModeAnswer {
    Silent,
    Unrecognized,
    Set,
    Reset,
    Malformed,
}

fn parse_mode_answer(reply: &[u8], mode: u16, private: bool) -> ModeAnswer {
    if reply.is_empty() {
        return ModeAnswer::Silent;
    }
    let text = String::from_utf8_lossy(reply);
    let prefix = if private { format!("\x1b[?{mode};") } else { format!("\x1b[{mode};") };
    let Some(rest) = text.strip_prefix(prefix.as_str()) else {
        return ModeAnswer::Malformed;
    };
    match rest.strip_suffix("$y") {
        Some("0") => ModeAnswer::Unrecognized,
        Some("1" | "3") => ModeAnswer::Set,
        Some("2" | "4") => ModeAnswer::Reset,
        _ => ModeAnswer::Malformed,
    }
}

fn mode_answers(setup: &[u8], mode: u16, private: bool) -> Three<ModeAnswer> {
    let q = if private { format!("\x1b[?{mode}$p") } else { format!("\x1b[{mode}$p") };
    let mut bytes = setup.to_vec();
    bytes.extend_from_slice(q.as_bytes());
    let replies = three_replies(&bytes);
    Three {
        mt: parse_mode_answer(&replies.mt, mode, private),
        rio: parse_mode_answer(&replies.rio, mode, private),
        wez: parse_mode_answer(&replies.wez, mode, private),
    }
}

/// Positive control for the mode reader — the exact failure `oracle.rs` documents, which
/// once made a whole axis pass while measuring nothing. Every engine must be seen to say
/// both `Set` and `Reset` for a mode that certainly flips.
#[test]
fn control_the_mode_reader_sees_a_flip_on_every_engine() {
    let on = mode_answers(b"\x1b[?25h", 25, true);
    let off = mode_answers(b"\x1b[?25l", 25, true);
    for (name, a, b) in
        [("mt", on.mt, off.mt), ("rio", on.rio, off.rio), ("wez", on.wez, off.wez)]
    {
        assert_eq!(a, ModeAnswer::Set, "{name} did not report ?25 set");
        assert_eq!(b, ModeAnswer::Reset, "{name} did not report ?25 reset");
    }
}

/// **I11 — DECRQM in its ANSI form**, the `PARTIAL` row. The matrix says only IRM and LNM
/// are answered and the rest are honestly reported as `0` = not recognised.
///
/// Two separable questions, and only the second can be a defect: *is the answer correct for
/// the modes that are implemented*, and *is an unimplemented mode refused honestly rather
/// than answered wrongly or met with silence*. Claiming `Reset` for a mode you do not model
/// is the dangerous answer — a client believes it and proceeds.
#[test]
fn i11_ansi_decrqm_is_honest_about_what_it_does_not_model() {
    // The two that are modelled must track their own setter.
    for (mode, name) in [(4u16, "IRM"), (20, "LNM")] {
        let set = mode_answers(format!("\x1b[{mode}h").as_bytes(), mode, false);
        let reset = mode_answers(format!("\x1b[{mode}l").as_bytes(), mode, false);
        println!("I11 {name} ({mode}): set {:?} reset {:?}", set, reset);
        assert_eq!(set.mt, ModeAnswer::Set, "I11 {name} must report itself set");
        assert_eq!(reset.mt, ModeAnswer::Reset, "I11 {name} must report itself reset");
    }

    // The ones that are not modelled must be refused, never described.
    for (mode, name) in [(2u16, "KAM"), (12, "SRM"), (
        21, "GATM/unassigned",
    )] {
        let three = mode_answers(b"", mode, false);
        println!("I11 {name} ({mode}) unmodelled: mt {:?} rio {:?} wez {:?}", three.mt, three.rio, three.wez);
        assert_ne!(
            three.mt,
            ModeAnswer::Silent,
            "I11 {name}: silence hangs a client that probes and waits"
        );
        assert_ne!(three.mt, ModeAnswer::Malformed, "I11 {name}: the answer is not a DECRPM");
        assert_eq!(
            three.mt,
            ModeAnswer::Unrecognized,
            "I11 {name}: we describe a mode we do not model — a client will believe it"
        );
    }
}

// ============================================================== J. OSC ===
// §6 names "OSC colour handling (J2, J5)" as unwitnessed. Two rows are `PARTIAL` and their
// gradings rest on reasoning rather than measurement: J2 says only indices 0–15 are
// settable, J5 that only OSC 10 accepts a set.

/// **J2 — OSC 4 palette query.** The query half is the one both sides can witness, since a
/// colour *set* is only observable through a subsequent query. Checked for framing first: an
/// OSC colour reply must echo the index and carry an `rgb:` spec, and its terminator must
/// mirror the request's (BEL in, BEL out; ST in, ST out) or a client's parser desynchronises.
#[test]
fn j2_osc4_query_framing_and_terminator_echo() {
    // ST-terminated request.
    let st = report_replies("J2 OSC 4 query index 1, ST-terminated", b"\x1b]4;1;?\x1b\\");
    assert!(st.mt.starts_with(b"\x1b]4;1;rgb:"), "must echo the index and an rgb: spec: {:?}", show(&st.mt));
    assert!(st.mt.ends_with(b"\x1b\\"), "an ST request must get an ST reply: {:?}", show(&st.mt));

    // BEL-terminated request — the same query, the other spelling.
    let bel = report_replies("J2 OSC 4 query index 1, BEL-terminated", b"\x1b]4;1;?\x07");
    assert!(bel.mt.starts_with(b"\x1b]4;1;rgb:"), "must echo the index: {:?}", show(&bel.mt));
    assert!(bel.mt.ends_with(b"\x07"), "a BEL request must get a BEL reply: {:?}", show(&bel.mt));

    // The bodies must be the same colour in both spellings.
    assert_eq!(&st.mt[..st.mt.len() - 2], &bel.mt[..bel.mt.len() - 1], "the terminator changed the colour");
}

/// **J2's substance — does a set actually take?** Set index 1 to a known colour, then read it
/// back. This is the only way the set half is observable at all.
#[test]
fn j2_osc4_set_then_query_round_trips() {
    let low = our_reply(b"\x1b]4;1;rgb:ff/00/00\x1b\\\x1b]4;1;?\x1b\\");
    println!("J2 set index 1 to ff0000, read back: {:?}", show(&low));
    assert!(
        low.contains(&b'f') || low.windows(2).any(|w| w == b"ff"),
        "a set to index 1 must be visible in the readback: {:?}",
        show(&low)
    );

    // The matrix says 16–255 are pinned to the theme. Whether that is observable: set one,
    // read it back, and see whether the value moved.
    let before = our_reply(b"\x1b]4;200;?\x1b\\");
    let after = our_reply(b"\x1b]4;200;rgb:ff/00/00\x1b\\\x1b]4;200;?\x1b\\");
    println!("J2 index 200 before {:?}, after a set {:?}", show(&before), show(&after));
    let rio_after = rio_reply(b"\x1b]4;200;rgb:ff/00/00\x1b\\\x1b]4;200;?\x1b\\");
    println!("J2 index 200 after a set, rio: {:?}", show(&rio_after));
}

/// **J2's boundary cases** — the ones a fuzzer or a careless program produces. None may hang,
/// panic, or answer something a client will misparse.
#[test]
fn j2_osc4_boundaries_and_malformed_input() {
    for (name, bytes) in [
        ("index 0", &b"\x1b]4;0;?\x1b\\"[..]),
        ("index 15", &b"\x1b]4;15;?\x1b\\"[..]),
        ("index 16", &b"\x1b]4;16;?\x1b\\"[..]),
        ("index 255", &b"\x1b]4;255;?\x1b\\"[..]),
        ("index 256 (out of range)", &b"\x1b]4;256;?\x1b\\"[..]),
        ("index 99999", &b"\x1b]4;99999;?\x1b\\"[..]),
        ("no index", &b"\x1b]4;?\x1b\\"[..]),
        ("empty", &b"\x1b]4\x1b\\"[..]),
        ("garbage spec", &b"\x1b]4;1;notacolour\x1b\\\x1b]4;1;?\x1b\\"[..]),
        ("multi-pair set", &b"\x1b]4;1;rgb:11/22/33;2;rgb:44/55/66\x1b\\\x1b]4;2;?\x1b\\"[..]),
    ] {
        let three = three_replies(bytes);
        println!(
            "J2 {name:>26}: mt {:?} | rio {:?} | wez {:?}",
            show(&three.mt),
            show(&three.rio),
            show(&three.wez)
        );
    }

    // **DEFECT J2-a, fixed 2026-08-17 (R3-04).** 16–255 answered nothing at all while both
    // oracles answered; the assertion here was `three.mt.is_empty()` for indices 16, 100 and
    // 255. It is now the whole range rather than those three, and the *value* is asserted
    // against wezterm byte for byte — a stronger bar than the row promised.
    let mut rio_disagreed = Vec::new();
    for index in 16u16..=255 {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        let three = three_replies(&bytes);
        let opening = format!("\x1b]4;{index};rgb:").into_bytes();
        assert!(
            three.mt.starts_with(&opening),
            "index {index} must answer, and answer about itself: {:?}",
            show(&three.mt)
        );
        assert_eq!(three.mt, three.wez, "index {index}: our answer must be wezterm's, byte for byte");
        assert!(!three.rio.is_empty(), "rio must answer index {index}");
        if three.rio != three.mt {
            rio_disagreed.push(index);
        }
    }
    // rio answers every index and disagrees about the *value* on most of the cube: it uses a
    // linear 0/51/102/153/204/255 ramp where xterm's `ctlseqs` — and wezterm, and the theme
    // table `palette_colour` reads — use 0/95/135/175/215/255. Recorded rather than charged to
    // anyone: the two witnesses agree that something must be reported, and only one of them
    // agrees with the specification about what. This is why J2-a's ✅ rests on the spec and on
    // wezterm, not on "two engines answered".
    println!(
        "J2 rio disagrees on {} of 240 indices, first few {:?}",
        rio_disagreed.len(),
        &rio_disagreed[..rio_disagreed.len().min(6)]
    );
    for index in [16u16, 231, 232, 255] {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        let three = three_replies(&bytes);
        assert_eq!(three.mt, three.rio, "index {index}: the cube's corners and the grey ramp are unanimous");
    }
    // Two controls, because a reader stuck at "answer" passes as quietly as one stuck at
    // "silence" (METHOD §6). The indices we answered all along must still answer —
    for index in [0u16, 7, 15] {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        assert!(!our_reply(&bytes).is_empty(), "index {index} must answer on our side");
    }
    // — and past the palette there is nothing to report, on any engine. `99999` is the one
    // that catches a bound checked after the cast rather than before it: as a `u8` it is 159,
    // an index that does have a colour.
    for index in ["256", "1000", "99999"] {
        let bytes = format!("\x1b]4;{index};?\x1b\\").into_bytes();
        let three = three_replies(&bytes);
        for (name, reply) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
            assert!(reply.is_empty(), "{name}: index {index} is past the palette: {:?}", show(reply));
        }
    }
}

/// **J5 — OSC 10/11/12 dynamic colours.** The matrix grades this `PARTIAL`: all three answer
/// a query, only OSC 10 accepts a set, and the reasoning given is that the renderer owns the
/// clear colour and the cursor has no model slot.
///
/// The correctness questions are separable. *Answering a query* is the one a program depends
/// on — `vim`, `neovim` and every background-detection heuristic query OSC 11 and wait. *Not
/// accepting a set* is a design choice with a stated rationale. So the probe asks both and
/// keeps them apart.
#[test]
fn j5_osc_10_11_12_queries_and_sets() {
    for (osc, name) in [(10u16, "foreground"), (11, "background"), (12, "cursor")] {
        let query = format!("\x1b]{osc};?\x1b\\");
        let three = three_replies(query.as_bytes());
        println!(
            "J5 OSC {osc} ({name}) query: mt {:?} | rio {:?} | wez {:?}",
            show(&three.mt),
            show(&three.rio),
            show(&three.wez)
        );
        assert!(
            !three.mt.is_empty(),
            "J5 OSC {osc}: a query answered with silence hangs every program that waits — \
             and background detection is the commonest such query"
        );
        let prefix = format!("\x1b]{osc};rgb:");
        assert!(
            three.mt.starts_with(prefix.as_bytes()),
            "J5 OSC {osc}: the reply must echo the number and an rgb: spec: {:?}",
            show(&three.mt)
        );
    }

    // The set half, measured rather than assumed: set, then read back, and see whether the
    // value moved on each engine.
    //
    // **Asserted since R3c, where it used to only print.** All three sets are honoured now
    // (R3-10, decision D-02): OSC 10 always was, OSC 11 was refused because the window
    // background belongs to the renderer, and OSC 12 for want of a model slot — and a terminal
    // that refuses a set while still answering the query lies about the same thing in the other
    // direction. The seam is that the core stores and reports; compositing stays the renderer's.
    for (osc, name) in [(10u16, "foreground"), (11, "background"), (12, "cursor")] {
        let before = our_reply(format!("\x1b]{osc};?\x1b\\").as_bytes());
        let after = our_reply(format!("\x1b]{osc};rgb:12/34/56\x1b\\\x1b]{osc};?\x1b\\").as_bytes());
        let wez_after = wez_reply(format!("\x1b]{osc};rgb:12/34/56\x1b\\\x1b]{osc};?\x1b\\").as_bytes());
        println!(
            "J5 OSC {osc} ({name}) set: ours {} | wezterm {}",
            if before == after { "IGNORED" } else { "took" },
            if wez_after.windows(2).any(|w| w == b"12") { "took" } else { "IGNORED" }
        );
        assert_ne!(
            before, after,
            "J5 OSC {osc} ({name}): the set must move the value a later query reports. \
             OSC 11 and OSC 12 read IGNORED here until R3-10"
        );
        assert!(
            after.windows(2).any(|w| w == b"12"),
            "J5 OSC {osc} ({name}): and it must be the colour that was set: {:?}",
            show(&after)
        );
        assert!(
            wez_after.windows(2).any(|w| w == b"12"),
            "J5 OSC {osc} ({name}): wezterm takes it too — the witness this row follows"
        );
    }
}

/// **J1 title, J3 OSC 7 cwd, J4 OSC 8 hyperlinks, J6 OSC 52 write** — the rows whose effect
/// is state rather than a reply. Read through our own accessors, with the boundary cases
/// clause 7 asks for: empty payloads, a missing terminator, and an over-long one.
#[test]
fn j1_j3_osc_state_boundaries() {
    let title_of = |bytes: &[u8]| {
        let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
        t.advance(bytes, 0);
        (t.state.title.clone(), t.title_revision())
    };

    let (plain, rev) = title_of(b"\x1b]0;hello\x1b\\");
    assert_eq!(plain, "hello", "OSC 0 must set the title");
    assert!(rev > 0, "and bump the revision so the UI can diff");

    assert_eq!(title_of(b"\x1b]2;via osc 2\x07").0, "via osc 2", "OSC 2 is the same slot");
    assert_eq!(title_of(b"\x1b]0;\x1b\\").0, "", "an empty title must clear it, not be ignored");

    // Unterminated: the title must not be set from a string that never ended.
    let (unterminated, unterminated_rev) = title_of(b"\x1b]0;never ends");
    println!("J1 unterminated OSC 0: title {unterminated:?}, revision {unterminated_rev}");

    // A control byte inside the payload — a sanitisation question, not a parsing one.
    println!("J1 title with an embedded newline: {:?}", title_of(b"\x1b]0;a\nb\x1b\\").0);

    // J3: OSC 7 keeps the path and discards the host, per the matrix.
    let cwd_of = |bytes: &[u8]| {
        let mut t = Term::new(SWEEP_COLS, SWEEP_ROWS);
        t.advance(bytes, 0);
        t.state.cwd.clone()
    };
    assert_eq!(cwd_of(b"\x1b]7;file://host/tmp/x\x1b\\"), Some("/tmp/x".into()), "host discarded, path kept");
    println!("J3 OSC 7 with no scheme: {:?}", cwd_of(b"\x1b]7;/tmp/y\x1b\\"));
    println!("J3 OSC 7 empty: {:?}", cwd_of(b"\x1b]7;\x1b\\"));
    println!("J3 OSC 7 percent-encoded: {:?}", cwd_of(b"\x1b]7;file://h/tmp/a%20b\x1b\\"));
}

// ============================================== Q. reset, O/F. alt screen ===
// §6 names "reset semantics (Q1–Q2)" and "resize of the alternate screen (O5)" as
// unwitnessed. Both are state-wide rather than cell-local, so both are read back through
// several channels at once — grid, cursor, modes and tab stops — because a reset that
// clears four of five things looks correct through any single one of them.

/// Everything a reset could plausibly be asked to touch, set to a non-default value.
const DIRTY: &[u8] = b"\x1b[?7l\x1b[?25l\x1b[?1h\x1b[?6h\x1b[4h\x1b[20h\x1b[2;5r\
\x1b[1;31;4m\x1b(0\x1b[1;13H\x1bH\x1b[3;3Hdirty";

/// **Q1 RIS, Q2 DECSTR** — what each one clears, read back through four channels.
///
/// The two are *supposed* to differ, and the difference is the point: RIS is a power-on
/// reset, DECSTR is a soft reset that must leave the screen and the cursor alone. An engine
/// that implements DECSTR as RIS passes any test that only looks at modes.
#[test]
fn q1_q2_reset_clears_the_right_things() {
    for (name, reset) in [("RIS", &b"\x1bc"[..]), ("DECSTR", &b"\x1b[!p"[..])] {
        let mut bytes = DIRTY.to_vec();
        bytes.extend_from_slice(reset);

        // Modes, via DECRQM, on all three engines.
        for (mode, private, label) in
            [(7u16, true, "DECAWM"), (25, true, "DECTCEM"), (1, true, "DECCKM"), (6, true, "DECOM"), (4, false, "IRM"), (20, false, "LNM")]
        {
            let three = mode_answers(&bytes, mode, private);
            println!("{name} {label}: mt {:?} rio {:?} wez {:?}", three.mt, three.rio, three.wez);
        }

        // Screen, cursor and the scroll region, ours against both witnesses.
        let rows = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let cursor = three_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!("{name} grid row2: mt {:?} rio {:?} wez {:?} qw {:?}", rows.mt[2], rows.rio[2], rows.wez[2], rows.qw[2]);
        println!("{name} cursor:   mt {:?} rio {:?} wez {:?}", cursor.mt, cursor.rio, cursor.wez);

        // Tab stops, probed the only way they are observable: tab and see where it lands.
        let mut probe = bytes.clone();
        probe.extend_from_slice(b"\x1b[1;1H\t");
        let tabs = tab_landing(&probe);
        println!("{name} first tab stop after reset: mt {:?} rio {:?} wez {:?} qw {:?}", tabs.mt, tabs.rio, tabs.wez, tabs.qw);

        // The scroll region, probed by scrolling and seeing what moves.
        let mut region = bytes.clone();
        region.extend_from_slice(b"\x1b[1;1HA\r\nB\r\nC\r\nD\r\nE\r\nF\r\nG");
        let after = four_rows(&region, SWEEP_COLS, SWEEP_ROWS);
        println!("{name} region after reset (7 lines into 6 rows): mt {:?}", after.mt);
        println!("{name}                                            rio {:?}", after.rio);
        println!("{name}                                            wez {:?}", after.wez);
    }
}

/// **Q2's distinguishing claim** — DECSTR must **not** clear the screen and must **not** move
/// the cursor, where RIS does both. The matrix says exactly this; here it is measured, and
/// against the witnesses rather than against the claim.
#[test]
fn q2_decstr_preserves_the_screen_where_ris_clears_it() {
    let painted = b"\x1b[1;1Hkeep me";
    let mut soft = painted.to_vec();
    soft.extend_from_slice(b"\x1b[!p");
    let mut hard = painted.to_vec();
    hard.extend_from_slice(b"\x1bc");

    let after_soft = four_rows(&soft, SWEEP_COLS, SWEEP_ROWS);
    let after_hard = four_rows(&hard, SWEEP_COLS, SWEEP_ROWS);
    after_soft.report("Q2 DECSTR — the screen must survive");
    after_hard.report("Q1 RIS — the screen must go");

    assert_eq!(after_soft.mt[0], "keep me", "DECSTR must not clear the screen");
    for (name, rows) in [("rio", &after_soft.rio), ("wez", &after_soft.wez), ("qw", &after_soft.qw)] {
        assert_eq!(rows[0], "keep me", "{name}: DECSTR must not clear the screen");
    }
    assert_eq!(after_hard.mt[0], "", "RIS must clear the screen");
}

/// **Q2-a, the defect this row's cited anchor never asserted.** `q1_q2_reset_clears_the_right_things`
/// *prints* the six mode answers and asserts none of them, and the test above is about the
/// screen — so there was no wrong-state assertion to invert here. This is the witness, built
/// rather than inverted (REMEDIATION §1.3).
///
/// LNM is not listed among DECSTR's effects, and wezterm keeps it. rio cannot witness this at
/// all: it does not implement DECSTR, so every mode answer after `\e[!p` is whatever the
/// prelude left — which is why it is printed here and not asserted; counting it would be
/// counting our own prelude. One witness, so the confidence is capped.
#[test]
fn q2_decstr_leaves_lnm_alone_where_ris_clears_it() {
    let soft = mode_answers(b"\x1b[20h\x1b[!p", 20, false);
    let hard = mode_answers(b"\x1b[20h\x1bc", 20, false);
    println!("Q2-a LNM after DECSTR: mt {:?} rio {:?} wez {:?}", soft.mt, soft.rio, soft.wez);
    println!("Q1   LNM after RIS:    mt {:?} rio {:?} wez {:?}", hard.mt, hard.rio, hard.wez);

    for (name, answer) in [("mt", soft.mt), ("wez", soft.wez)] {
        assert_eq!(answer, ModeAnswer::Set, "{name}: DECSTR must leave LNM as it found it");
    }
    // The control that keeps the assertion above from passing on a terminal that answers
    // `Set` to everything: the same probe through RIS, which *is* specified to clear LNM.
    assert_eq!(hard.mt, ModeAnswer::Reset, "RIS must clear LNM");
    assert_eq!(hard.wez, ModeAnswer::Reset, "wez: RIS must clear LNM");
}

/// **Q1's documented deviation** — RIS keeps scrollback and theme where a literal RIS would
/// drop them. The matrix records this as deliberate. It is only a *deviation* if the oracles
/// really do clear history, which Pass 1 never checked.
#[test]
fn q1_ris_and_the_scrollback_the_matrix_says_it_keeps() {
    let fill = b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n9\r\n10";

    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(fill, 0);
    let before = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);
    ours.advance(b"\x1bc", 0);
    let after = ours.line_range().end - ours.line_range().start - u64::from(SWEEP_ROWS);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, fill);
    let rio_before = rio.grid.history_size();
    parser.advance(&mut rio, b"\x1bc");
    let rio_after = rio.grid.history_size();

    println!("Q1 RIS scrollback: mt {before}→{after}, rio {rio_before}→{rio_after}");
    assert!(before > 0 && rio_before > 0, "the fill produced no history — the reader is blind");
}

/// **O5 / F6 — the alternate screen across a resize.** §6 names this unwitnessed, and it is
/// the one resize question with a known ecosystem split: on a shrink, which rows survive?
///
/// The matrix said `resize_dropping(…, 0)` keeps the **top**, "as a canvas should". Measured,
/// both independent lineages keep the **bottom**: a six-row alternate screen shrunk to three
/// leaves `A4 A5 A6` in rio and in wezterm, and left `A1 A2 A3` here. A full-screen program puts
/// its status line on the last row, so keeping the top discarded the row the user reads.
///
/// **Session R3c changed it to keep the bottom** (R3-09, decision D-01 — "follow the majority",
/// and it is 2 of 2 measured). **The test's own name said `keeps_the_top`**, so inverting the
/// assertion alone would have left a name that lies; it is renamed with it.
///
/// The second half of the probe is the one where a real bug would live and it is unchanged:
/// after switching back, **is the parked primary intact?** That half covers O6, which this
/// decision does not touch.
#[test]
fn o5_f6_alternate_screen_resize_keeps_the_bottom_and_the_primary() {
    // Numbered rows on the alternate screen, so a survivor names itself.
    let setup = b"\x1b[?1049hA1\r\nA2\r\nA3\r\nA4\r\nA5\r\nA6";

    let mut ours = Term::new(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(b"P1\r\nP2\r\nP3\r\nP4\r\nP5\r\nP6", 0);
    let primary_before = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);
    ours.advance(setup, 0);
    ours.resize(SWEEP_COLS, 3);
    let alt_after: Vec<String> = our_rows_of(&ours, SWEEP_COLS, 3);

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(b"P1\r\nP2\r\nP3\r\nP4\r\nP5\r\nP6");
    wez.advance_bytes(setup);
    wez.resize(TerminalSize { rows: 3, cols: SWEEP_COLS as usize, pixel_width: 0, pixel_height: 0, dpi: 0 });
    let wez_alt = wez_rows_of(&mut wez, SWEEP_COLS, 3);

    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    let mut parser = Processor::default();
    parser.advance(&mut rio, b"P1\r\nP2\r\nP3\r\nP4\r\nP5\r\nP6");
    parser.advance(&mut rio, setup);
    rio.resize(Size { cols: SWEEP_COLS as usize, rows: 3 });
    let rio_alt = rio_rows_of(&rio, SWEEP_COLS, 3);

    println!("O5 alt after a 6→3 shrink:\n  mt  {alt_after:?}\n  rio {rio_alt:?}\n  wez {wez_alt:?}");
    let trimmed = |rows: &[String]| rows.iter().map(|r| r.trim_end().to_string()).collect::<Vec<_>>();
    assert_eq!(
        trimmed(&alt_after),
        vec!["A4", "A5", "A6"],
        "R3-09: the shrink must keep the last rows — the status line is on the last one. Read \
         [A1, A2, A3] while we dropped from the bottom"
    );
    assert_eq!(trimmed(&rio_alt), trimmed(&alt_after), "rio keeps the same three rows");
    assert_eq!(trimmed(&wez_alt), trimmed(&alt_after), "and so does wezterm — 2 of 2 measured");

    // Back to the primary, at the original height, and the question that matters.
    ours.resize(SWEEP_COLS, SWEEP_ROWS);
    ours.advance(b"\x1b[?1049l", 0);
    let primary_after = our_rows_of(&ours, SWEEP_COLS, SWEEP_ROWS);
    println!("O5 primary before {primary_before:?}\nO5 primary after  {primary_after:?}");
    assert_eq!(
        primary_after, primary_before,
        "the parked primary did not survive an alternate-screen resize round trip"
    );
}

/// **F6's other half** — the three alternate-screen codes are supposed to differ from each
/// other, and 1049 alone is supposed to save and restore the cursor. An engine that treats
/// all three alike passes any test that only checks the screen contents.
#[test]
fn f6_the_three_alt_screen_codes_are_distinguished() {
    for (code, saves_cursor) in [(47u16, false), (1047, false), (1049, true)] {
        let bytes = format!("\x1b[3;5Hprimary\x1b[?{code}halt\x1b[?{code}l").into_bytes();
        let cursor = three_cursor(&bytes, SWEEP_COLS, SWEEP_ROWS);
        let rows = four_rows(&bytes, SWEEP_COLS, SWEEP_ROWS);
        println!(
            "F6 ?{code} (saves cursor: {saves_cursor}): cursor mt {:?} rio {:?} wez {:?}\n     grid mt {:?}",
            cursor.mt, cursor.rio, cursor.wez, rows.mt[2]
        );
        // `\e[3;5H` is 1-based, so the text starts at column 4.
        assert_eq!(rows.mt[2], "    primary", "the primary screen's text must come back after ?{code}l");
    }
}

// ============================================================ L. mouse ===
// **A single-witness family, and that is stated rather than worked around.** `rio-vt` and
// `alacritty_terminal` encode no input at all — they are parsers, and a parser cannot
// witness an encoder. `wezterm-term` has `mouse_event`, so it is the only runtime oracle
// here; the second lineage is xterm's `ctlseqs`, which is documentary rather than executable.
// Every verdict in this family is therefore capped at MEDIUM confidence.

use mt_core::mouse::{Button, MouseEvent as MtMouse, MouseModifiers, Tracking, encode};
use wezterm_term::input::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

/// What MetalTerm puts on the wire for one pointer event.
fn mt_mouse(tracking: Tracking, kind: MtMouse, button: Button, col: u16, row: u16, mods: MouseModifiers) -> Vec<u8> {
    let mut out = Vec::new();
    encode(tracking, kind, button, col, row, mods, &mut out);
    out
}

/// What wezterm puts on the wire for the same event, with the modes it needs set first.
///
/// **A release must be preceded by its press.** wezterm tracks which buttons are down and
/// drops a release for a button it never saw pressed — the first version of this helper sent
/// the release alone, got nothing back, and reported a divergence that was the harness's own
/// doing. `prelude` carries the events that establish the state; only the bytes produced by
/// the **last** event are returned.
fn wez_mouse_after(
    modes: &[u8],
    prelude: &[(MouseEventKind, MouseButton)],
    kind: MouseEventKind,
    button: MouseButton,
    x: usize,
    y: i64,
    mods: KeyModifiers,
    cols: u16,
) -> Vec<u8> {
    let replies = WezReplies::default();
    let mut term = wez_term_raw(cols, SWEEP_ROWS, Box::new(replies.clone()));
    term.advance_bytes(modes);

    let mut send = |k: MouseEventKind, b: MouseButton| {
        term.mouse_event(MouseEvent {
            kind: k,
            x,
            y,
            x_pixel_offset: 0,
            y_pixel_offset: 0,
            button: b,
            modifiers: mods,
        })
        .expect("wezterm rejected the pointer event");
    };
    for (k, b) in prelude {
        send(*k, *b);
    }
    // Let the prelude's own bytes land, then take the mark.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mark = replies.0.lock().expect("sole other holder").len();
    send(kind, button);

    // Short deadline: an empty answer is a real result here (a report the engine declines to
    // send), so this must not sit for seconds on every such case.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    loop {
        {
            let buf = replies.0.lock().expect("the writer thread is the only other holder");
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

fn wez_mouse(modes: &[u8], kind: MouseEventKind, button: MouseButton, x: usize, y: i64, mods: KeyModifiers, cols: u16) -> Vec<u8> {
    wez_mouse_after(modes, &[], kind, button, x, y, mods, cols)
}

/// Positive control. The failure this guards is the one that would make the whole family
/// vacuous: an encoder that returns empty for everything, on either side.
#[test]
fn control_both_mouse_encoders_produce_bytes_and_vary() {
    let sgr = Tracking { buttons: true, sgr: true, ..Default::default() };
    let a = mt_mouse(sgr, MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default());
    let b = mt_mouse(sgr, MtMouse::Press, Button::Left, 9, 4, MouseModifiers::default());
    assert!(!a.is_empty(), "our encoder produced nothing for a wanted event");
    assert_ne!(a, b, "our encoder answers a constant — the column is not reaching it");

    let w = wez_mouse(b"\x1b[?1000h\x1b[?1006h", MouseEventKind::Press, MouseButton::Left, 3, 4, KeyModifiers::NONE, SWEEP_COLS);
    assert!(!w.is_empty(), "wezterm's encoder produced nothing — the writer is not wired");
    // And the off case: with no tracking mode, nothing may be sent.
    let silent = mt_mouse(Tracking::default(), MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default());
    assert!(silent.is_empty(), "we sent a report the child never asked for");
}

/// **L2 `?1000`, L5 `?1006`, L11 wheel, L12 modifiers** — the encodings a program actually
/// receives, ours against wezterm's byte for byte.
#[test]
fn l2_l5_l11_l12_sgr_and_legacy_encodings_match_wezterm() {
    let sgr = Tracking { buttons: true, sgr: true, ..Default::default() };
    let legacy = Tracking { buttons: true, ..Default::default() };
    let sgr_modes: &[u8] = b"\x1b[?1000h\x1b[?1006h";
    let legacy_modes: &[u8] = b"\x1b[?1000h";

    let cases: Vec<(String, Vec<u8>, Vec<u8>)> = vec![
        (
            "SGR left press at (3,4)".into(),
            mt_mouse(sgr, MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default()),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::Left, 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "SGR left release at (3,4)".into(),
            mt_mouse(sgr, MtMouse::Release, Button::Left, 3, 4, MouseModifiers::default()),
            wez_mouse_after(sgr_modes, &[(MouseEventKind::Press, MouseButton::Left)], MouseEventKind::Release, MouseButton::Left, 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "SGR middle press".into(),
            mt_mouse(sgr, MtMouse::Press, Button::Middle, 3, 4, MouseModifiers::default()),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::Middle, 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "SGR right press".into(),
            mt_mouse(sgr, MtMouse::Press, Button::Right, 3, 4, MouseModifiers::default()),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::Right, 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "SGR wheel up (L11: own bank)".into(),
            mt_mouse(sgr, MtMouse::Wheel, Button::WheelUp, 3, 4, MouseModifiers::default()),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::WheelUp(1), 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "SGR wheel down".into(),
            mt_mouse(sgr, MtMouse::Wheel, Button::WheelDown, 3, 4, MouseModifiers::default()),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::WheelDown(1), 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "SGR shift+left (L12: modifier bits)".into(),
            mt_mouse(sgr, MtMouse::Press, Button::Left, 3, 4, MouseModifiers { shift: true, ..Default::default() }),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::Left, 3, 4, KeyModifiers::SHIFT, SWEEP_COLS),
        ),
        (
            "SGR ctrl+left".into(),
            mt_mouse(sgr, MtMouse::Press, Button::Left, 3, 4, MouseModifiers { control: true, ..Default::default() }),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::Left, 3, 4, KeyModifiers::CTRL, SWEEP_COLS),
        ),
        (
            "SGR alt+left".into(),
            mt_mouse(sgr, MtMouse::Press, Button::Left, 3, 4, MouseModifiers { alt: true, ..Default::default() }),
            wez_mouse(sgr_modes, MouseEventKind::Press, MouseButton::Left, 3, 4, KeyModifiers::ALT, SWEEP_COLS),
        ),
        (
            "legacy left press at (3,4)".into(),
            mt_mouse(legacy, MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default()),
            wez_mouse(legacy_modes, MouseEventKind::Press, MouseButton::Left, 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "legacy left release at (3,4)".into(),
            mt_mouse(legacy, MtMouse::Release, Button::Left, 3, 4, MouseModifiers::default()),
            wez_mouse_after(legacy_modes, &[(MouseEventKind::Press, MouseButton::Left)], MouseEventKind::Release, MouseButton::Left, 3, 4, KeyModifiers::NONE, SWEEP_COLS),
        ),
        (
            "legacy at (0,0) — the coordinate origin".into(),
            mt_mouse(legacy, MtMouse::Press, Button::Left, 0, 0, MouseModifiers::default()),
            wez_mouse(legacy_modes, MouseEventKind::Press, MouseButton::Left, 0, 0, KeyModifiers::NONE, SWEEP_COLS),
        ),
    ];

    let mut differ = Vec::new();
    for (name, ours, theirs) in &cases {
        println!("L {name:>40}: ours {:?} | wezterm {:?}", show(ours), show(theirs));
        if ours != theirs {
            differ.push(format!("{name}: ours {:?}, wezterm {:?}", show(ours), show(theirs)));
        }
    }
    assert!(differ.is_empty(), "mouse encodings differ from the only runtime witness:\n  {}", differ.join("\n  "));
}

/// **L10 — the 223-column refusal**, the sharpest single probe in the family. The legacy
/// encoding puts a coordinate in one byte as `32 + n`, so it cannot name a column past 223.
/// The matrix says MetalTerm **refuses to send** rather than wrapping the coordinate, on the
/// grounds that a program survives a missing report better than a wrong one.
///
/// A wide terminal is needed: wezterm clamps pointer coordinates to the screen, so on a
/// 20-column screen the boundary is unreachable.
#[test]
fn l10_the_legacy_encoding_past_223_columns() {
    const WIDE: u16 = 300;
    let legacy = Tracking { buttons: true, ..Default::default() };
    let sgr = Tracking { buttons: true, sgr: true, ..Default::default() };

    for col in [221u16, 222, 223, 224, 250] {
        let ours = mt_mouse(legacy, MtMouse::Press, Button::Left, col, 0, MouseModifiers::default());
        let theirs = wez_mouse(b"\x1b[?1000h", MouseEventKind::Press, MouseButton::Left, col as usize, 0, KeyModifiers::NONE, WIDE);
        // The same column under SGR, which has no such limit and must always report.
        let ours_sgr = mt_mouse(sgr, MtMouse::Press, Button::Left, col, 0, MouseModifiers::default());
        println!(
            "L10 col {col:>3}: legacy ours {:?} | wezterm {:?} || SGR ours {:?}",
            show(&ours),
            show(&theirs),
            show(&ours_sgr)
        );
        assert!(!ours_sgr.is_empty(), "SGR has no coordinate limit and must report column {col}");
    }

    // The contract, pinned: at and below the limit we report, past it we stay silent.
    assert!(!mt_mouse(legacy, MtMouse::Press, Button::Left, 222, 0, MouseModifiers::default()).is_empty());
    assert!(mt_mouse(legacy, MtMouse::Press, Button::Left, 223, 0, MouseModifiers::default()).is_empty(), "past the limit we must send nothing rather than a wrong coordinate");
}

/// **L1 `?9` X10, L3 `?1002`, L4 `?1003`** — the gating question: which events each mode
/// lets through. The matrix makes three specific claims — X10 sends no release and carries
/// no modifier bits, and `?1003` motion uses button 3 rather than a fake left-drag.
#[test]
fn l1_l3_l4_which_events_each_mode_reports() {
    let x10 = Tracking { x10: true, ..Default::default() };
    let buttons = Tracking { buttons: true, ..Default::default() };
    let drag = Tracking { drag: true, ..Default::default() };
    let any = Tracking { any_motion: true, ..Default::default() };
    let shift = MouseModifiers { shift: true, ..Default::default() };

    for (name, tracking) in [("?9 X10", x10), ("?1000", buttons), ("?1002", drag), ("?1003", any)] {
        let press = mt_mouse(tracking, MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default());
        let release = mt_mouse(tracking, MtMouse::Release, Button::Left, 3, 4, MouseModifiers::default());
        let dragging = mt_mouse(tracking, MtMouse::Drag, Button::Left, 3, 4, MouseModifiers::default());
        let motion = mt_mouse(tracking, MtMouse::Motion, Button::Left, 3, 4, MouseModifiers::default());
        println!(
            "L {name:>7}: press {:?} release {:?} drag {:?} motion {:?}",
            show(&press), show(&release), show(&dragging), show(&motion)
        );
    }

    // X10's three documented properties.
    assert!(!mt_mouse(x10, MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default()).is_empty(), "X10 reports presses");
    assert!(mt_mouse(x10, MtMouse::Release, Button::Left, 3, 4, MouseModifiers::default()).is_empty(), "X10 has no release event");
    assert_eq!(
        mt_mouse(x10, MtMouse::Press, Button::Left, 3, 4, shift),
        mt_mouse(x10, MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default()),
        "X10's byte has nowhere to put a modifier — setting the bits makes a shift-click decode as button 3"
    );
    // A child that asked for 1000 *as well* is not in the X10-only case and gets modifiers.
    let both = Tracking { x10: true, buttons: true, ..Default::default() };
    assert_ne!(
        mt_mouse(both, MtMouse::Press, Button::Left, 3, 4, shift),
        mt_mouse(both, MtMouse::Press, Button::Left, 3, 4, MouseModifiers::default()),
        "?9 plus ?1000 must carry modifiers"
    );

    // L4: motion with no button uses button 3, not a fake left-drag.
    // `C` is 0x43; the wire value is `32 + code`, so code = 35 = 32 (the motion bit) + 3
    // (button 3, "no button"). A fake left-drag would be 32 + 0 = 32, i.e. a space.
    let motion = mt_mouse(any, MtMouse::Motion, Button::Left, 3, 4, MouseModifiers::default());
    assert_eq!(motion, b"\x1b[MC$%", "?1003 motion must report the no-button code, not button 0");
    let dragging = mt_mouse(any, MtMouse::Drag, Button::Left, 3, 4, MouseModifiers::default());
    assert_eq!(dragging, b"\x1b[M@$%", "a real drag is the motion bit plus button 0");
    assert_ne!(motion, dragging, "button-free motion and a left-drag must not encode alike");

    // The gate itself: ?1002 must not report button-free motion, ?1000 must not report drag.
    assert!(mt_mouse(drag, MtMouse::Motion, Button::Left, 3, 4, MouseModifiers::default()).is_empty(), "?1002 does not report button-free motion");
    assert!(mt_mouse(buttons, MtMouse::Drag, Button::Left, 3, 4, MouseModifiers::default()).is_empty(), "?1000 does not report drag");
}

// ==================================================== G. SGR / rendition ===
// **Session R4a — Pass 2 completion, group G.** Fifteen rows: G1–G5, G7–G11, G13–G16, G19.
// `SEM-C:1198` lists every one of them as *"covered by `oracle.rs`'s grid / SGR / cursor /
// mode / scrollback comparisons, to the extent those comparisons reach them"*, and says in the
// same breath that the membership is **inferred from what `oracle.rs` compares, not from a
// per-row check**. Doing the per-row check is what this section is.
//
// **Eight of the fifteen are reached by nothing, and `oracle.rs` says so itself.** Its `Attrs`
// — now `tests/attrs/mod.rs`, moved there under R4-02 — carries six axes and its doc comment
// names the exclusions as deliberate: colour (because the three engines resolve it at
// different times, so a naive comparison measures whose default palette is whose), SGR 7
// (same reason, from the other side), and blink and overline (because rio's `StyleFlags` can
// represent neither). Those exclusions are correct engineering. They are also, one for one,
// **G13 G14 G15 G16 G8 G7 G11** plus G19's background half. `grep -in colo tests/oracle.rs`
// returns the wezterm palette config and three doc comments and nothing else: no comparison in
// this repository reads a cell's colour.
//
// So this section does not widen `Attrs`. Widening it would reintroduce exactly the artifact
// its comment records. It builds **aimed, cell-local, palette-independent** readers instead:
//
// - an *equivalence-class* reading of colour — "which cells in this row share an ink" — which
//   every engine can answer in its own palette, and which therefore compares across three;
// - a *literal* RGB reading, admissible for **G15 only**, where all three carry the triple;
// - an underline-*kind* reading, because all three distinguish `4:n` and the shared `Attrs`
//   provably folds them to a bool;
// - blink and overline read from ours and wezterm, with rio recorded as **unable to witness**
//   rather than counted as agreeing.
//
// **The `G` column of the matrix is unavailable to this session** — `libghostty-vt` needs Zig
// exactly 0.15.2 and the feature is off (decision **D-08**), so where a row below says "three
// engines" it means mt-core, rio and wezterm, and where it says "one witness" it means one.
//
// `mod attrs;` is declared **at the end of this file on purpose**: `audit/ADDENDUM.md` cites
// eight `semantics.rs:<line>` anchors written the day before this session, and a declaration
// at the top would have shifted every one of them silently. Nothing above this banner moved.

mod attrs;
use attrs::{Attrs, our_attrs, rio_attrs, wez_attrs};

// ------------------------------------------------------ the flag axes ---

/// The shared `Attrs` readers over a whole grid, through **this file's** wezterm constructor.
///
/// `oracle.rs` has a walker of the same name built on its own `wez_term`, which injects `?7h`.
/// This one does not, for the reason stated at `wez_term_raw`: it must not be the harness that
/// decides an autowrap question. That is why the walkers are per-file and only the readers are
/// shared — R4-02 asks for the readers not to be duplicated, and they are not.
fn wez_attr_grid_raw(bytes: &[u8], cols: u16, rows: u16) -> Vec<Vec<Attrs>> {
    let mut term = wez_term_raw(cols, rows, Box::new(Vec::new()));
    term.advance_bytes(bytes);
    let screen = term.screen_mut();
    (0..rows)
        .map(|row| {
            (0..cols)
                .map(|col| match screen.get_cell(col as usize, i64::from(row)) {
                    Some(cell) => wez_attrs(cell),
                    None => Attrs::default(),
                })
                .collect()
        })
        .collect()
}

/// The six shared flag axes of one cell, on three engines.
fn three_attrs(bytes: &[u8], col: u16, row: u16) -> Three<Attrs> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let wez = wez_attr_grid_raw(bytes, SWEEP_COLS, SWEEP_ROWS);
    Three {
        mt: our_attrs(&mine, col, row),
        rio: rio_attrs(&rio, col as usize, row as usize),
        wez: wez[row as usize][col as usize],
    }
}

// --------------------------------------------------- the underline kind ---

/// Which underline, not whether. All three engines distinguish the `4:n` styles — we in three
/// bits (`flags::UNDERLINE_STYLE_SHIFT`), rio in five separate `StyleFlags`, wezterm in an
/// `Underline` enum — and the shared `Attrs` folds all of that to one bool
/// (`style.flags.intersects(ALL_UNDERLINES)`), which is why G5 needed a reader of its own.
///
/// There is deliberately no `Other` variant. An earlier draft carried one for `4:9` — a style
/// none of the three names — on the assumption that some engine would report it distinctly.
/// Measured, none does: all three fold an unnamed style to `Single`, so a seventh variant
/// would have been an enum arm no reader could ever produce, which is the shape of a witness
/// that cannot say a thing and is never noticed for it.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum UnderKind {
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

fn our_under(term: &Term, col: u16, row: u16) -> UnderKind {
    use mt_core::screen::{UnderlineStyle, flags};
    let Some(cell) = term.cell(col, row) else {
        return UnderKind::None;
    };
    if cell.flags & flags::UNDERLINE == 0 {
        return UnderKind::None;
    }
    match UnderlineStyle::from_flags(cell.flags) {
        UnderlineStyle::Single => UnderKind::Single,
        UnderlineStyle::Double => UnderKind::Double,
        UnderlineStyle::Curly => UnderKind::Curly,
        UnderlineStyle::Dotted => UnderKind::Dotted,
        UnderlineStyle::Dashed => UnderKind::Dashed,
    }
}

fn rio_under(term: &Crosswords<VoidListener>, col: usize, row: usize) -> UnderKind {
    use rio_vt::crosswords::style::StyleFlags;
    let square = term.grid[Line(row as i32)][Column(col)];
    let styles = term.grid.style_set.styles();
    let Some(style) = styles.get(square.style_id() as usize) else {
        return UnderKind::None;
    };
    let f = style.flags;
    if f.contains(StyleFlags::DOUBLE_UNDERLINE) {
        UnderKind::Double
    } else if f.contains(StyleFlags::UNDERCURL) {
        UnderKind::Curly
    } else if f.contains(StyleFlags::DOTTED_UNDERLINE) {
        UnderKind::Dotted
    } else if f.contains(StyleFlags::DASHED_UNDERLINE) {
        UnderKind::Dashed
    } else if f.contains(StyleFlags::UNDERLINE) {
        UnderKind::Single
    } else {
        UnderKind::None
    }
}

fn wez_under(cell: &wezterm_term::Cell) -> UnderKind {
    use wezterm_term::Underline;
    match cell.attrs().underline() {
        Underline::None => UnderKind::None,
        Underline::Single => UnderKind::Single,
        Underline::Double => UnderKind::Double,
        Underline::Curly => UnderKind::Curly,
        Underline::Dotted => UnderKind::Dotted,
        Underline::Dashed => UnderKind::Dashed,
    }
}

fn three_under(bytes: &[u8], col: u16, row: u16) -> Three<UnderKind> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let wez_kind = match wez.screen_mut().get_cell(col as usize, i64::from(row)) {
        Some(cell) => wez_under(cell),
        None => UnderKind::None,
    };
    Three { mt: our_under(&mine, col, row), rio: rio_under(&rio, col as usize, row as usize), wez: wez_kind }
}

// ---------------------------------------------------------- the ink axis ---

/// **The instrument group G needed and this repository did not have.**
///
/// A cell's colour cannot be compared across the three directly, and `attrs/mod.rs` explains
/// why: we store `fg`/`bg` already resolved through the active theme, rio stores an
/// `AnsiColor` and wezterm a `ColorAttribute`, both resolved at draw time against a palette of
/// their own. Comparing the values measures whose defaults are whose.
///
/// What *is* comparable is the **partition**: which cells of a row carry the same ink as which
/// other cells. Every engine can answer that inside its own representation, and the answer is
/// a sequence of small integers with no palette in it. `[0, 0, 1, 0]` means "cells 0, 1 and 3
/// share an ink and cell 2 does not", and that sentence is true or false independently of what
/// the ink actually is.
///
/// The one thing it cannot see is two *distinct* SGR spellings that resolve to the same value
/// — `\e[31m` and a `38;2` triple that happens to equal the theme's red would be one class for
/// us and two for the witnesses. That is a real difference and it is `i9`'s subject, not this
/// reader's; the probes below never mix spellings inside one row for exactly that reason.
fn classes<T: PartialEq>(keys: &[T]) -> Vec<usize> {
    let mut out = Vec::with_capacity(keys.len());
    let mut seen: Vec<&T> = Vec::new();
    for k in keys {
        let id = match seen.iter().position(|s| *s == k) {
            Some(i) => i,
            None => {
                seen.push(k);
                seen.len() - 1
            }
        };
        out.push(id);
    }
    out
}

/// One row's `(foreground, background)` pairs, spelled in each engine's own vocabulary. Only
/// ever consumed by [`classes`] — the strings are compared with each other, never across
/// engines.
fn our_inks(term: &Term, cols: u16, row: u16) -> Vec<String> {
    (0..cols)
        .map(|col| match term.cell(col, row) {
            Some(cell) => format!("{:08x}/{:08x}", cell.fg, cell.bg),
            None => "none/none".to_string(),
        })
        .collect()
}

fn rio_inks(term: &Crosswords<VoidListener>, cols: u16, row: u16) -> Vec<String> {
    (0..cols)
        .map(|col| {
            let square = term.grid[Line(i32::from(row))][Column(col as usize)];
            let styles = term.grid.style_set.styles();
            match styles.get(square.style_id() as usize) {
                Some(style) => format!("{:?}/{:?}", style.fg, style.bg),
                None => "none/none".to_string(),
            }
        })
        .collect()
}

fn wez_inks(term: &mut Terminal, cols: u16, row: u16) -> Vec<String> {
    let screen = term.screen_mut();
    (0..cols)
        .map(|col| match screen.get_cell(col as usize, i64::from(row)) {
            Some(cell) => format!("{:?}/{:?}", cell.attrs().foreground(), cell.attrs().background()),
            None => "none/none".to_string(),
        })
        .collect()
}

/// The ink partition of one row, on three engines — the shape every colour row below reads.
fn three_ink_classes(bytes: &[u8], row: u16) -> Three<Vec<usize>> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    Three {
        mt: classes(&our_inks(&mine, SWEEP_COLS, row)),
        rio: classes(&rio_inks(&rio, SWEEP_COLS, row)),
        wez: classes(&wez_inks(&mut wez, SWEEP_COLS, row)),
    }
}

/// Whether two named cells carry the same ink, asked of each engine **inside its own
/// representation**. The partition reader above answers this for one row; G19 needs it across
/// rows, because the cell a scroll blanks and the cell that records what the pen was are not
/// on the same line.
fn three_same_ink(bytes: &[u8], a: (u16, u16), b: (u16, u16)) -> Three<bool> {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, bytes);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    Three {
        mt: our_inks(&mine, SWEEP_COLS, a.1)[a.0 as usize] == our_inks(&mine, SWEEP_COLS, b.1)[b.0 as usize],
        rio: rio_inks(&rio, SWEEP_COLS, a.1)[a.0 as usize] == rio_inks(&rio, SWEEP_COLS, b.1)[b.0 as usize],
        wez: wez_inks(&mut wez, SWEEP_COLS, a.1)[a.0 as usize] == wez_inks(&mut wez, SWEEP_COLS, b.1)[b.0 as usize],
    }
}

/// The literal triple, admissible for **G15 and nothing else**: `38;2`/`48;2` is the one
/// spelling all three carry as an RGB value rather than as an index into a palette of their
/// own, so here — and only here — the values themselves can be compared.
fn three_rgb(bytes: &[u8], col: u16, row: u16) -> Three<Option<(u8, u8, u8)>> {
    use rio_vt::config::colors::AnsiColor;
    use wezterm_term::color::ColorAttribute;

    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    // `fg` is RGBA8 packed `(r << 24) | (g << 16) | (b << 8) | a` — `term.rs`'s `rgba`.
    let mt = mine.cell(col, row).map(|c| {
        ((c.fg >> 24) as u8, ((c.fg >> 16) & 0xff) as u8, ((c.fg >> 8) & 0xff) as u8)
    });

    let mut rio_t = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio_t, bytes);
    let square = rio_t.grid[Line(i32::from(row))][Column(col as usize)];
    let styles = rio_t.grid.style_set.styles();
    let rio = styles.get(square.style_id() as usize).and_then(|s| match s.fg {
        AnsiColor::Spec(rgb) => Some((rgb.r, rgb.g, rgb.b)),
        _ => None,
    });

    let mut wez_t = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez_t.advance_bytes(bytes);
    let wez = wez_t.screen_mut().get_cell(col as usize, i64::from(row)).and_then(|c| {
        match c.attrs().foreground() {
            ColorAttribute::TrueColorWithDefaultFallback(t)
            | ColorAttribute::TrueColorWithPaletteFallback(t, _) => {
                let (r, g, b, _) = t.to_srgb_u8();
                Some((r, g, b))
            }
            _ => None,
        }
    });

    Three { mt, rio, wez }
}

// ------------------------------------------- the two one-witness axes ---

/// SGR 5/6 blink and SGR 53 overline, as **ours and wezterm** — and rio's inability to
/// represent either, stated rather than counted.
///
/// `attrs/mod.rs` leaves both out because rio's `StyleFlags` has no bit for them. That is the
/// right call for a grid sweep and it is also the reason G7 and G11 have never been measured
/// at all. Here they are measured with the witness that exists, and the row's confidence is
/// written down as what one witness buys — the same shape `SEM-C:993-1000` uses for the mouse
/// rows, which have wezterm and nobody else.
///
/// `blink` is wezterm's three-valued `Blink`, kept three-valued on purpose: we fold SGR 6 into
/// SGR 5's bit and the matrix's G7 row says so, so a bool here would hide the one thing worth
/// measuring.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Rare {
    blink_slow: bool,
    blink_rapid: bool,
    overline: bool,
}

fn our_rare(term: &Term, col: u16, row: u16) -> Rare {
    use mt_core::screen::{ext_flags, flags};
    let Some(cell) = term.cell(col, row) else {
        return Rare { blink_slow: false, blink_rapid: false, overline: false };
    };
    Rare {
        // One bit for both, by design — SGR 6 sets the same flag SGR 5 does.
        blink_slow: cell.ext & ext_flags::BLINK != 0,
        blink_rapid: false,
        overline: cell.flags & flags::OVERLINE != 0,
    }
}

fn wez_rare(cell: &wezterm_term::Cell) -> Rare {
    use wezterm_term::Blink;
    let a = cell.attrs();
    Rare {
        blink_slow: a.blink() == Blink::Slow,
        blink_rapid: a.blink() == Blink::Rapid,
        overline: a.overline(),
    }
}

/// Ours and wezterm's reading of the two axes rio cannot represent. Deliberately **not** a
/// `Three`: there is no third value to put in it, and a `Three` with a default in the rio slot
/// is precisely the constant-answering witness METHOD §6 is about.
fn two_rare(bytes: &[u8], col: u16, row: u16) -> (Rare, Rare) {
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(bytes, 0);
    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(bytes);
    let theirs = match wez.screen_mut().get_cell(col as usize, i64::from(row)) {
        Some(cell) => wez_rare(cell),
        None => Rare { blink_slow: false, blink_rapid: false, overline: false },
    };
    (our_rare(&mine, col, row), theirs)
}

// =========================================== positive controls, group G ===
// METHOD §6, once per reader. Each must be shown able to say **both** things.

/// **The mirrored control R4-02 asks for.** `oracle.rs`'s
/// `the_attribute_readers_actually_see_an_attribute` proves the shared readers see an
/// attribute under *that* file's harness — the one with the `?7h` equaliser. This file builds
/// wezterm differently, so the same readers need the same proof here, or every "they agree"
/// below could be three readers agreeing on `Attrs::default()`.
#[test]
fn control_the_shared_attribute_readers_see_an_attribute_here_too() {
    let bytes = b"\x1b[1mB\x1b[0m\x1b[3mI\x1b[0m\x1b[4mU\x1b[0m\x1b[9mS\x1b[0m\x1b[2mD\x1b[0m";
    for (col, name) in [(0u16, "bold"), (1, "italic"), (2, "underline"), (3, "strike"), (4, "dim")] {
        let three = three_attrs(bytes, col, 0);
        assert_ne!(three.mt, Attrs::default(), "our reader saw no {name} at col {col}");
        assert_ne!(three.rio, Attrs::default(), "rio's reader saw no {name} at col {col}");
        assert_ne!(three.wez, Attrs::default(), "wezterm's reader saw no {name} at col {col}");
        assert!(three.unanimous(), "{name}: the three disagreed — {three:?}");
    }
    // The other half: an untouched cell must read back as nothing on all three, or the
    // readers are stuck at "some attribute".
    let plain = three_attrs(b"x", 0, 0);
    assert_eq!(plain.mt, Attrs::default(), "our reader invents an attribute on plain text");
    assert!(plain.unanimous(), "plain text disagreed: {plain:?}");
}

/// The underline-kind reader can tell the kinds apart, and is not answering `Single` to
/// everything. Both halves matter: a reader that collapsed `4:3` to `Single` would make G5
/// pass while measuring exactly what the shared `Attrs` already measures.
#[test]
fn control_the_underline_kind_reader_can_tell_two_kinds_apart() {
    let single = three_under(b"\x1b[4mU", 0, 0);
    let curly = three_under(b"\x1b[4:3mU", 0, 0);
    assert_eq!(single.mt, UnderKind::Single, "our reader cannot see a plain underline");
    assert_eq!(curly.mt, UnderKind::Curly, "our reader folds 4:3 into a plain underline");
    assert_ne!(single.rio, curly.rio, "rio's reader answers one kind for two");
    assert_ne!(single.wez, curly.wez, "wezterm's reader answers one kind for two");
    let none = three_under(b"U", 0, 0);
    assert_eq!(
        (none.mt, none.rio, none.wez),
        (UnderKind::None, UnderKind::None, UnderKind::None),
        "an unstyled cell is not underlined on any engine"
    );
}

/// The ink reader can say **same** and **different**, on each engine separately. Without the
/// first half a partition of all-zeroes would look like agreement; without the second, a
/// reader that gave every cell its own class would too.
#[test]
fn control_the_ink_class_reader_can_say_same_and_different() {
    // Three cells: red, default, red again. Same-different-same, on every engine.
    let three = three_ink_classes(b"\x1b[31mA\x1b[39mB\x1b[31mC", 0);
    for (name, row) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
        assert_eq!(row[0], row[2], "{name}: two cells written under one SGR read as two inks");
        assert_ne!(row[0], row[1], "{name}: a coloured cell and a default cell read as one ink");
    }
    // And the flat case: four cells, one ink, no partition at all.
    let flat = three_ink_classes(b"\x1b[31mABCD", 0);
    for (name, row) in [("mt", &flat.mt), ("rio", &flat.rio), ("wez", &flat.wez)] {
        assert_eq!(&row[..4], &[0, 0, 0, 0], "{name}: one SGR run came back partitioned");
    }
}

/// The literal-triple reader reads the triple that was set, on all three, and answers `None`
/// where no triple was set — the half that stops "all three agree" from meaning "all three
/// returned `None`".
#[test]
fn control_the_truecolour_reader_reads_the_triple_and_knows_when_there_is_none() {
    let set = three_rgb(b"\x1b[38;2;17;34;51mX", 0, 0);
    assert_eq!(
        (set.mt, set.rio, set.wez),
        (Some((17, 34, 51)), Some((17, 34, 51)), Some((17, 34, 51))),
        "the truecolour reader did not read back what was set: {set:?}"
    );
    let unset = three_rgb(b"\x1b[31mX", 0, 0);
    assert_eq!(unset.rio, None, "rio reported a triple for an indexed colour");
    assert_eq!(unset.wez, None, "wezterm reported a triple for an indexed colour");
}

/// The blink and overline readers are not stuck, on either engine that has them.
#[test]
fn control_the_blink_and_overline_readers_are_not_stuck() {
    let (mt_on, wez_on) = two_rare(b"\x1b[5m\x1b[53mX", 0, 0);
    assert!(mt_on.blink_slow && mt_on.overline, "our reader sees neither blink nor overline");
    assert!(wez_on.blink_slow && wez_on.overline, "wezterm's reader sees neither");
    let (mt_off, wez_off) = two_rare(b"X", 0, 0);
    assert!(!mt_off.blink_slow && !mt_off.overline, "our reader is stuck on");
    assert!(!wez_off.blink_slow && !wez_off.overline, "wezterm's reader is stuck on");
}

// ================================================== the fifteen G rows ===

/// One row of cells, cell *i* written under `sgrs[i]` — the shape every ink-partition probe
/// below reads. The character is the same everywhere on purpose: the partition is about ink.
fn ink_row(sgrs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in sgrs {
        out.extend_from_slice(format!("\x1b[{s}mX").as_bytes());
    }
    out
}

/// **G1 — SGR 0 reset, and the matrix's "also on empty params".**
///
/// Every axis this session can read is set at once and then cleared two ways: `\e[0m`, and the
/// empty-parameter `\e[m` the row's note names. A reset that missed one axis on one engine is
/// the whole question, so the probe asserts on the full `Attrs`, on the underline *kind*, on
/// the ink partition and on the two one-witness axes rather than on any single bit.
#[test]
fn g1_sgr_0_and_the_empty_parameter_reset_every_axis() {
    let all = "1;2;3;4:3;5;7;8;9;53;31;41";
    for (name, reset) in [("SGR 0", "0"), ("empty params", "")] {
        let bytes = ink_row(&[all, reset]);
        let three = three_attrs(&bytes, 1, 0);
        assert_eq!(three.mt, Attrs::default(), "{name}: our flags survived the reset — {three:?}");
        assert!(three.unanimous(), "{name}: the three disagree after a reset — {three:?}");
        assert_eq!(three_under(&bytes, 1, 0).mt, UnderKind::None, "{name}: our underline survived");

        let (mine, wez) = two_rare(&bytes, 1, 0);
        assert_eq!(mine, wez, "{name}: blink/overline disagree with wezterm after a reset");
        assert!(!mine.blink_slow && !mine.overline, "{name}: our blink or overline survived");

        // The ink half: a reset cell must share its ink with an untouched one, on all three.
        let with_plain = ink_row(&[all, reset, "39;49"]);
        let ink = three_ink_classes(&with_plain, 0);
        for (engine, row) in [("mt", &ink.mt), ("rio", &ink.rio), ("wez", &ink.wez)] {
            assert_eq!(row[1], row[2], "{name}: {engine} — a reset cell does not carry default ink");
            assert_ne!(row[0], row[1], "{name}: {engine} — the reader saw no colour to reset");
        }
    }
}

/// **G2 — intensity as one axis (1 / 2 / 22), and the row's own note is too strong.**
///
/// `MATRIX:253` reads *"Bold clears dim and vice-versa — aligned to both witnesses after
/// `attributes_agree_under_the_consensus_rule`"*. Measured at the boundary that alignment did
/// not name — **both intensities live at once** — the two witnesses do not agree with each
/// other: wezterm carries a three-valued `Intensity` and takes the later code, rio carries
/// `BOLD` and `DIM` as independent bits and ends up holding both. We are with wezterm.
///
/// So the consensus rule has nothing to convict us with (`witnesses_split`), and this is
/// recorded as a split rather than as agreement — a witness answering for a reason of its own
/// is not a witness, which is the whole of METHOD §6.
#[test]
fn g2_intensity_is_one_axis_where_the_witnesses_allow_the_question() {
    // The unambiguous half: one intensity at a time, and `22` clearing whichever stands.
    for (name, sgr, want) in [
        ("bold alone", "1", (true, false)),
        ("dim alone", "2", (false, true)),
        ("bold then 22", "1;22", (false, false)),
        ("dim then 22", "2;22", (false, false)),
    ] {
        let three = three_attrs(&ink_row(&[sgr]), 0, 0);
        assert_eq!((three.mt.bold, three.mt.dim), want, "{name}: ours — {three:?}");
        assert!(three.unanimous(), "{name}: the three disagree — {three:?}");
    }

    // The half the row's note asserts and the witnesses will not settle. Both spellings are
    // asked, because "one SGR with two parameters" and "two SGRs" reach the intensity state
    // by different routes and an engine may treat them differently.
    for (name, sgr) in [
        ("bold then dim, one SGR", "1;2"),
        ("dim then bold, one SGR", "2;1"),
        ("bold then dim, two SGRs", "1m\x1b[2"),
        ("dim then bold, two SGRs", "2m\x1b[1"),
    ] {
        let three = three_attrs(&ink_row(&[sgr]), 0, 0);
        println!(
            "G2 {name}: mt ({}, {}) rio ({}, {}) wez ({}, {})  [bold, dim]",
            three.mt.bold, three.mt.dim, three.rio.bold, three.rio.dim, three.wez.bold, three.wez.dim
        );
        assert!(
            three.witnesses_split(),
            "{name}: the witnesses agreed after all — this probe's premise, and the verdict \
             filed against it, need re-taking: {three:?}"
        );
        assert!(!three.ours_alone(), "{name}: the consensus rule convicts us — {three:?}");
        assert_eq!(three.mt, three.wez, "{name}: we no longer side with the one-axis engine — {three:?}");
        assert!(
            three.mt.bold ^ three.mt.dim,
            "{name}: ours holds both intensities, which is the thing the row says it does not"
        );
        assert!(three.rio.bold && three.rio.dim, "{name}: rio no longer holds both — {three:?}");
    }
}

/// **G3 italic, G4 underline, G9 hidden, G10 strike** — the four axes the shared `Attrs`
/// reaches directly, each set and each cleared by its own reset code. Four rows in one probe
/// because they share a shape and nothing about them interacts.
#[test]
fn g3_g4_g9_g10_the_simple_axes_set_and_clear() {
    let axes: [(&str, &str, &str, fn(&Attrs) -> bool); 4] = [
        ("G3 italic", "3", "23", |a| a.italic),
        ("G4 underline", "4", "24", |a| a.underline),
        ("G9 hidden", "8", "28", |a| a.hidden),
        ("G10 strike", "9", "29", |a| a.strike),
    ];
    for (row, set, clear, read) in axes {
        let on = three_attrs(&ink_row(&[set]), 0, 0);
        assert!(read(&on.mt), "{row}: ours did not set it — {on:?}");
        assert!(on.unanimous(), "{row}: the three disagree once set — {on:?}");

        let off = three_attrs(&ink_row(&[&format!("{set};{clear}")]), 0, 0);
        assert!(!read(&off.mt), "{row}: ours did not clear it — {off:?}");
        assert_eq!(off.mt, Attrs::default(), "{row}: clearing it disturbed another axis — {off:?}");
        assert!(off.unanimous(), "{row}: the three disagree once cleared — {off:?}");
    }
}

/// **G5 — the `4:n` underline styles**, the row the shared `Attrs` provably cannot witness:
/// it folds every kind into one bool (`intersects(ALL_UNDERLINES)`), so until this probe the
/// only thing established about `4:3` was that it underlines *something*.
///
/// Five named styles, plus the two boundaries that matter: `4:0` is "off" and not a style, and
/// `4:9` is a style nobody names — where the matrix's own G5 note ("`UnderlineStyle` in 3
/// bits") meets an engine that has an enum instead.
#[test]
fn g5_underline_styles_are_distinguished_not_folded() {
    for (param, want) in [
        ("4", UnderKind::Single),
        ("4:1", UnderKind::Single),
        ("4:2", UnderKind::Double),
        ("4:3", UnderKind::Curly),
        ("4:4", UnderKind::Dotted),
        ("4:5", UnderKind::Dashed),
    ] {
        let three = three_under(&ink_row(&[param]), 0, 0);
        assert_eq!(three.mt, want, "{param}: ours read the wrong kind — {three:?}");
        assert!(three.unanimous(), "{param}: the three read different kinds — {three:?}");
        // And the shared `Attrs` sees the same cell as a plain bool, which is the point.
        assert!(three_attrs(&ink_row(&[param]), 0, 0).mt.underline, "{param}: not underlined at all");
    }

    // `4:0` turns it off; it is not a sixth style.
    let off = three_under(&ink_row(&["4:3;4:0"]), 0, 0);
    assert_eq!(off.mt, UnderKind::None, "4:0 left an underline standing — {off:?}");
    assert!(off.unanimous(), "4:0 read differently across the three — {off:?}");

    // `24` clears a styled underline, not just a plain one.
    let cleared = three_under(&ink_row(&["4:5;24"]), 0, 0);
    assert_eq!(cleared.mt, UnderKind::None, "SGR 24 did not clear a dashed underline — {cleared:?}");
    assert!(cleared.unanimous(), "SGR 24 read differently across the three — {cleared:?}");

    // An unnamed style. `mt-core` documents "an unknown style still underlines"; measured, all
    // three go further and agree on *which* — they fold it to a plain single underline.
    let unknown = three_under(&ink_row(&["4:9"]), 0, 0);
    assert_ne!(unknown.mt, UnderKind::None, "4:9 dropped the underline entirely on ours");
    assert_eq!(unknown.mt, UnderKind::Single, "4:9 is no longer folded to a plain underline");
    assert!(unknown.unanimous(), "4:9 is no longer read alike by the three — {unknown:?}");
}

/// **G7 — blink 5 / 6 / 25, with one witness.** rio's `StyleFlags` has no blink bit at all
/// (`attrs/mod.rs` says so and that is why the shared reader omits the axis), so this row has
/// **wezterm and nobody else** — the same one-witness shape `SEM-C` records for the L rows,
/// and it is written down here rather than implied.
///
/// The measurable question is the matrix's own G7 note, "5 and 6 folded to one bit": wezterm
/// carries a three-valued `Blink`, we carry one flag. The fold is a real difference and this
/// probe pins its exact extent.
#[test]
fn g7_blink_folds_slow_and_rapid_where_wezterm_separates_them() {
    let (slow_mt, slow_wez) = two_rare(&ink_row(&["5"]), 0, 0);
    assert!(slow_mt.blink_slow, "SGR 5 did not set our blink bit");
    assert!(slow_wez.blink_slow, "SGR 5 is not slow blink on wezterm");

    let (rapid_mt, rapid_wez) = two_rare(&ink_row(&["6"]), 0, 0);
    assert!(rapid_mt.blink_slow, "SGR 6 must set the same one bit SGR 5 does");
    assert!(!rapid_mt.blink_rapid, "we have no rapid bit to set");
    assert!(rapid_wez.blink_rapid, "SGR 6 is rapid blink on wezterm");
    println!(
        "G7 the fold, measured: SGR 6 → mt {{slow {} rapid {}}} · wez {{slow {} rapid {}}}",
        rapid_mt.blink_slow, rapid_mt.blink_rapid, rapid_wez.blink_slow, rapid_wez.blink_rapid
    );

    // SGR 25 clears both spellings, on both engines.
    for set in ["5", "6"] {
        let (mt, wez) = two_rare(&ink_row(&[&format!("{set};25")]), 0, 0);
        assert!(!mt.blink_slow, "SGR 25 did not clear our blink after SGR {set}");
        assert!(!wez.blink_slow && !wez.blink_rapid, "SGR 25 did not clear wezterm's after SGR {set}");
    }
}

/// **G8 — inverse 7 / 27, a difference in kind that no grid comparison can state.**
///
/// `attrs/mod.rs` excludes SGR 7 from the shared axes because we apply it at write time — the
/// cell is stored with its foreground and background already exchanged — while rio and wezterm
/// store a bit and exchange at draw time. So the two representations disagree by construction
/// and neither is wrong; what has to be established is that the **observable result** is the
/// same, and that is what the ink partition can say and a bit comparison cannot.
///
/// Read: an inverse cell's `(fg, bg)` must equal the swap of a plain cell's, and `27` must put
/// it back. On the witnesses the same fact appears as a flag, so both spellings are asserted.
#[test]
fn g8_inverse_is_resolved_at_write_time_and_the_result_matches() {
    let bytes = ink_row(&["31;44", "7", "27"]);

    // Ours: cell 1 is the swap of cell 0, cell 2 is cell 0 again.
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(&bytes, 0);
    let plain = mine.cell(0, 0).expect("cell 0");
    let inverse = mine.cell(1, 0).expect("cell 1");
    let back = mine.cell(2, 0).expect("cell 2");
    assert_eq!(
        (inverse.fg, inverse.bg),
        (plain.bg, plain.fg),
        "SGR 7 did not exchange the pair at write time"
    );
    assert_eq!((back.fg, back.bg), (plain.fg, plain.bg), "SGR 27 did not put the pair back");
    assert_ne!(plain.fg, plain.bg, "the probe needs a pen whose two halves differ");

    // The witnesses: same fact, spelled as a bit, and their stored ink is *unchanged* — which
    // is exactly why the ink partition below reads differently on us than on them.
    let mut rio = rio_term(SWEEP_COLS, SWEEP_ROWS);
    Processor::default().advance(&mut rio, &bytes);
    let rio_flag = |col: usize| {
        use rio_vt::crosswords::style::StyleFlags;
        let square = rio.grid[Line(0)][Column(col)];
        rio.grid.style_set.styles()[square.style_id() as usize].flags.contains(StyleFlags::INVERSE)
    };
    assert!(!rio_flag(0) && rio_flag(1) && !rio_flag(2), "rio's INVERSE bit does not follow 7/27");

    let mut wez = wez_term_raw(SWEEP_COLS, SWEEP_ROWS, Box::new(Vec::new()));
    wez.advance_bytes(&bytes);
    let screen = wez.screen_mut();
    let wez_flag: Vec<bool> =
        (0..3).map(|col| screen.get_cell(col, 0).map(|c| c.attrs().reverse()).unwrap_or(false)).collect();
    assert_eq!(wez_flag, [false, true, false], "wezterm's reverse bit does not follow 7/27");

    // And the difference in kind, stated as a measurement rather than as a claim: ours
    // partitions the row into two inks, the witnesses into one.
    let ink = three_ink_classes(&bytes, 0);
    assert_eq!(ink.mt[..3], [0, 1, 0], "ours must show the exchange as a different ink");
    assert_eq!(ink.rio[..3], [0, 0, 0], "rio stores one ink and a bit");
    assert_eq!(ink.wez[..3], [0, 0, 0], "wezterm stores one ink and a bit");
}

/// **G11 — overline 53 / 55, with one witness.** rio has no overline bit either. Same shape
/// as G7 and the same caveat: one witness, and it is named.
#[test]
fn g11_overline_has_exactly_one_witness_and_agrees_with_it() {
    let (on_mt, on_wez) = two_rare(&ink_row(&["53"]), 0, 0);
    assert!(on_mt.overline, "SGR 53 did not set our overline");
    assert_eq!(on_mt.overline, on_wez.overline, "SGR 53 disagrees with the only witness");

    let (off_mt, off_wez) = two_rare(&ink_row(&["53;55"]), 0, 0);
    assert!(!off_mt.overline, "SGR 55 did not clear our overline");
    assert_eq!(off_mt.overline, off_wez.overline, "SGR 55 disagrees with the only witness");

    // 53 must not disturb the axes the shared reader can see — the cheap way this could be
    // wrong is a bit collision, and `flags::OVERLINE` sits next to `UNDERLINE_STYLE_MASK`.
    let three = three_attrs(&ink_row(&["53"]), 0, 0);
    assert_eq!(three.mt, Attrs::default(), "SGR 53 set something else as well — {three:?}");
    assert_eq!(three_under(&ink_row(&["53"]), 0, 0).mt, UnderKind::None, "SGR 53 set an underline");
}

/// **G13 — the indexed banks: 30–37, 40–47, 90–97, 100–107.**
///
/// Read as a partition, not as values: eight cells written under eight codes must fall into
/// eight classes on every engine, and the same code twice must fall into one. That is
/// palette-independent — it is true of xterm's defaults, of ours and of rio's alike — where
/// comparing the resolved colours would only measure whose theme is whose.
///
/// The bright bank is the half worth measuring: **ours resolves through the theme**, so
/// `\e[90m` and `\e[30m` collapsing into one class would be a real defect of the theme
/// mapping that no witness could show us, because rio and wezterm keep the index and can
/// never collapse anything.
#[test]
fn g13_the_four_indexed_banks_are_sixteen_distinct_inks() {
    for (bank, base) in [("fg normal", 30u16), ("bg normal", 40), ("fg bright", 90), ("bg bright", 100)] {
        let codes: Vec<String> = (0..8).map(|i| (base + i).to_string()).collect();
        let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
        let ink = three_ink_classes(&ink_row(&refs), 0);
        assert_eq!(ink.mt[..8], [0, 1, 2, 3, 4, 5, 6, 7], "{bank}: ours does not give eight inks — {ink:?}");
        assert!(ink.unanimous(), "{bank}: the three partition the bank differently — {ink:?}");
    }

    // Normal against bright, in one row: sixteen codes, sixteen inks, no collapse.
    let codes: Vec<String> = (0..8).map(|i| (30 + i).to_string()).chain((0..8).map(|i| (90 + i).to_string())).collect();
    let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
    let ink = three_ink_classes(&ink_row(&refs), 0);
    assert_eq!(ink.mt[..16], (0..16).collect::<Vec<_>>()[..], "the bright bank collides with the normal one — {ink:?}");
    assert!(ink.unanimous(), "the three disagree about the two banks — {ink:?}");

    // The same code twice is one ink — the half that stops "sixteen classes" from meaning
    // "the reader gives every cell its own".
    let repeat = three_ink_classes(&ink_row(&["31", "32", "31"]), 0);
    for (engine, row) in [("mt", &repeat.mt), ("rio", &repeat.rio), ("wez", &repeat.wez)] {
        assert_eq!(row[..3], [0, 1, 0], "{engine}: one code gave two inks — {repeat:?}");
    }
}

/// **G14 — `38;5` / `48;5`.** The same partition reading, over the three regions of the
/// 256-colour space that are built differently: the first sixteen (aliases of the indexed
/// bank), the 6×6×6 cube, and the greyscale ramp.
///
/// **The cube's *values* are known to differ** — `audit/ADDENDUM.md` §1.1 records rio using a
/// linear `0/51/102/…` ramp against xterm's `0/95/135/175/215/255` on 208 of 240 indices —
/// which is exactly why this row is read as a partition. Distinctness is the property `38;5`
/// has to have; agreeing about what colour index 100 *is* is a palette question and belongs to
/// J2, where it is already filed.
#[test]
fn g14_the_256_colour_space_partitions_the_same_way_on_three_engines() {
    for (region, indices) in [
        ("low sixteen", vec![0u16, 1, 7, 8, 9, 15]),
        ("the cube", vec![16, 21, 100, 196, 230, 231]),
        ("the grey ramp", vec![232, 240, 248, 255]),
    ] {
        let codes: Vec<String> = indices.iter().map(|i| format!("38;5;{i}")).collect();
        let refs: Vec<&str> = codes.iter().map(String::as_str).collect();
        let ink = three_ink_classes(&ink_row(&refs), 0);
        let want: Vec<usize> = (0..indices.len()).collect();
        assert_eq!(ink.mt[..indices.len()], want[..], "{region}: ours collapsed two indices — {ink:?}");
        assert!(ink.unanimous(), "{region}: the three partition it differently — {ink:?}");
    }

    // The background spelling, and a repeat, in one row.
    let bg = three_ink_classes(&ink_row(&["48;5;17", "48;5;18", "48;5;17"]), 0);
    for (engine, row) in [("mt", &bg.mt), ("rio", &bg.rio), ("wez", &bg.wez)] {
        assert_eq!(row[..3], [0, 1, 0], "{engine}: `48;5` did not partition — {bg:?}");
    }
}

/// **G15 — truecolour `38;2` / `48;2`, the one colour row that can be compared literally.**
///
/// Every other colour row goes through the partition reader because the three engines resolve
/// an index against a palette of their own. `38;2` carries the triple itself, so here — and
/// only here — the values are the same question on all three and are asserted as such.
#[test]
fn g15_truecolour_is_carried_as_the_literal_triple() {
    for triple in [(0u8, 0u8, 0u8), (1, 2, 3), (17, 34, 51), (255, 255, 255), (212, 130, 111)] {
        let (r, g, b) = triple;
        let three = three_rgb(&ink_row(&[&format!("38;2;{r};{g};{b}")]), 0, 0);
        assert_eq!(three.mt, Some(triple), "ours did not keep the triple — {three:?}");
        assert!(three.unanimous(), "the three read different triples for {triple:?} — {three:?}");
    }

    // `48;2` as a partition, since the literal reader is a foreground one: two triples that
    // differ by one unit must not collapse anywhere.
    let bg = three_ink_classes(&ink_row(&["48;2;10;20;30", "48;2;10;20;31", "48;2;10;20;30"]), 0);
    for (engine, row) in [("mt", &bg.mt), ("rio", &bg.rio), ("wez", &bg.wez)] {
        assert_eq!(row[..3], [0, 1, 0], "{engine}: two distinct backgrounds collapsed — {bg:?}");
    }
}

/// **G16 — default fg / bg (39 / 49), and the `DEFAULT_FG` flag the row exists for.**
///
/// The matrix's note is not about the SGR codes at all: *"`DEFAULT_FG` exists so a live theme
/// change can retint only theme-coloured cells"*. So the row has two halves, and only the
/// first is differential.
///
/// The second half is the cross-check this session's block asks for by name. R3-05 changed
/// DECRQSS **because of** this flag — an indexed colour now reports as its index rather than
/// as a resolved triple — so the flag and the readback have to agree about one thing: a cell
/// whose foreground is the theme's default is a cell whose SGR readback names no foreground.
/// If those two ever disagree, a client that saves and restores SGR moves cells between the
/// two populations, which is the defect I9-a was.
#[test]
fn g16_default_fg_and_bg_and_the_decrqss_readback_agree() {
    use mt_core::screen::flags;

    // The differential half: `39` and `49` return the cell to the ink an untouched cell has.
    let bytes = ink_row(&["31;41", "39;49", "0"]);
    let ink = three_ink_classes(&bytes, 0);
    for (engine, row) in [("mt", &ink.mt), ("rio", &ink.rio), ("wez", &ink.wez)] {
        assert_eq!(row[1], row[2], "{engine}: `39;49` and `0` left different ink");
        assert_ne!(row[0], row[1], "{engine}: the reader saw nothing to return from");
    }
    // Each half on its own, so a probe that only ever moved both cannot pass by accident.
    let fg_only = three_ink_classes(&ink_row(&["31", "39", "0"]), 0);
    let bg_only = three_ink_classes(&ink_row(&["41", "49", "0"]), 0);
    for (name, three) in [("39", &fg_only), ("49", &bg_only)] {
        for (engine, row) in [("mt", &three.mt), ("rio", &three.rio), ("wez", &three.wez)] {
            assert_eq!(row[1], row[2], "{engine}: `{name}` did not restore the default");
            assert_ne!(row[0], row[1], "{engine}: `{name}`'s probe set no colour to begin with");
        }
    }

    // The flag half, which is ours alone: set on a default-foreground cell, clear on a
    // coloured one, and back on again after `39`.
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(&ink_row(&["0", "31", "39", "38;2;1;2;3"]), 0);
    let has_default = |col: u16| mine.cell(col, 0).expect("cell").flags & flags::DEFAULT_FG != 0;
    assert!(has_default(0), "an untouched cell is not marked as theme-coloured");
    assert!(!has_default(1), "an indexed foreground still claims to follow the theme");
    assert!(has_default(2), "`39` did not put the cell back into the theme-following population");
    assert!(!has_default(3), "a truecolour foreground still claims to follow the theme");

    // The cross-check: the flag and the DECRQSS readback must name the same population.
    // wezterm refuses `$q m` and rio has no DECRQSS at all (`SEM-C:1585-1586`), so this half
    // is graded against internal consistency, exactly as I9 is — no oracle is implied.
    let sgr_of = |bytes: &[u8]| {
        let reply = our_reply(bytes);
        assert!(reply.starts_with(b"\x1bP1$r") && reply.ends_with(b"m\x1b\\"), "not an SGR readback: {:?}", show(&reply));
        String::from_utf8_lossy(&reply[5..reply.len() - 3]).to_string()
    };
    assert_eq!(sgr_of(b"\x1bP$qm\x1b\\"), "0", "a fresh pen reports a foreground it does not have");
    assert_eq!(sgr_of(b"\x1b[31m\x1bP$qm\x1b\\"), "0;31", "an indexed foreground is not reported as its index");
    assert_eq!(sgr_of(b"\x1b[31m\x1b[39m\x1bP$qm\x1b\\"), "0", "`39` left a foreground in the readback");
    assert_eq!(sgr_of(b"\x1b[41m\x1b[49m\x1bP$qm\x1b\\"), "0", "`49` left a background in the readback");
}

/// **G19 — "an erased cell carries the pen's background", the B5 rule.**
///
/// Deliberately **not** tested only through an erase. `pen.blank()` is handed to every erase
/// *and* to every scroll and line insertion, and the erase path is the one that already has
/// witnesses; testing there alone would witness the fast path and nothing else, which is what
/// this session's block warns about. So the same question is asked six ways: `ECH`, `EL`,
/// `ED`, `IL`, `SU`, and a scroll caused by ordinary output running off the bottom.
///
/// It also lands squarely on the two filed blank-pen findings —
/// `is_known_blank_pen_divergence` (A1: a blank where we carry no attributes and a witness
/// carries the pen's) and `is_pen_on_a_blank_the_witnesses_cleared` (R2x-04's subject, where
/// two divergences cancel). Both are about the **flag** axes on a blank. This row is about the
/// **background**, which neither predicate can see, so the two do not overlap — and the probe
/// asserts the flag axes separately below so the boundary between them is measured rather than
/// assumed.
#[test]
fn g19_every_path_that_blanks_a_cell_carries_the_pens_background() {
    // Every row is filled first, by absolute placement rather than by newlines, so that the
    // fill itself never scrolls and each case's blanked row is at a known index. `MARKER` is
    // written last, at the top right, under the same pen — it is the independent reading of
    // "what the pen's background actually is", and it sits where no case blanks after it.
    const MARKER: &str = "\x1b[1;20H\x1b[41mZ";
    let fill = {
        let mut out = Vec::new();
        for row in 1..=SWEEP_ROWS {
            out.extend_from_slice(format!("\x1b[{row};1HXXXXXXXXXX").as_bytes());
        }
        out
    };

    // **The control for the reading the loop below uses.** "The blanked cell shares an ink
    // with the marker" would be true of every cell on every engine if the marker's ink were
    // the default one, so first: a cell written *without* the pen must not share it. All
    // three must say no, or the six answers that follow mean nothing.
    let mut plain = fill.clone();
    plain.extend_from_slice(MARKER.as_bytes());
    let different = three_same_ink(&plain, (0, 0), (SWEEP_COLS - 1, 0));
    assert_eq!(
        (different.mt, different.rio, different.wez),
        (false, false, false),
        "the marker cell's ink is indistinguishable from an unpenned cell's — {different:?}"
    );

    // Each case names the cell it expects to have been blanked — the whole point of covering
    // six paths is lost if they are all read at (0, 0), which only the in-row erases touch.
    let cases: [(&str, &str, (u16, u16)); 6] = [
        ("ECH", "\x1b[1;1H\x1b[41m\x1b[3X", (0, 0)),
        ("EL", "\x1b[1;1H\x1b[41m\x1b[K", (0, 0)),
        ("ED", "\x1b[1;1H\x1b[41m\x1b[J", (0, 0)),
        // IL at visible row 1 pushes a blank row in at row 1.
        ("IL", "\x1b[2;1H\x1b[41m\x1b[L", (0, 1)),
        // SU brings the blank row in at the bottom.
        ("SU", "\x1b[41m\x1b[S", (0, SWEEP_ROWS - 1)),
        // And so does a newline on the last row — the path ordinary output takes.
        ("scroll by output", "\x1b[6;1H\x1b[41m\r\n", (0, SWEEP_ROWS - 1)),
    ];
    for (name, tail, (col, row)) in cases {
        let mut bytes = fill.clone();
        bytes.extend_from_slice(tail.as_bytes());
        bytes.extend_from_slice(MARKER.as_bytes());

        let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
        mine.advance(&bytes, 0);

        let pen_bg = mine.cell(SWEEP_COLS - 1, 0).expect("the marker cell").bg;
        assert_ne!(pen_bg, 0, "{name}: the pen's background is not set, so the probe measures nothing");
        assert_eq!(ours(&mine, col, row), " ", "{name}: the cell under test was not blanked at all");
        assert_eq!(
            mine.cell(col, row).map(|c| c.bg),
            Some(pen_bg),
            "{name}: the blanked cell did not take the pen's background"
        );

        // **And the same question put to the witnesses**, on every path and not only on the
        // in-row erase. Asked as "does the blanked cell carry the same ink as a cell written
        // under that pen", inside each engine's own representation, because the marker is on
        // another row and a per-row partition cannot reach across.
        let same = three_same_ink(&bytes, (col, row), (SWEEP_COLS - 1, 0));
        assert!(same.mt, "{name}: our own reading disagrees with the `bg` field — the readers differ");
        if same.witnesses_split() {
            println!("G19 {name}: WITNESSES SPLIT — mt {} rio {} wez {}", same.mt, same.rio, same.wez);
        } else {
            assert!(
                !same.ours_alone(),
                "{name}: both witnesses agree against us about the pen's background — {same:?}"
            );
            assert!(same.unanimous(), "{name}: unreachable — split was ruled out above: {same:?}");
        }
    }

    // The witnesses, on the one case all three model identically — an in-row erase. This is
    // the differential half; the paths above are asserted against `mt-core`'s own rule because
    // a scroll region's blanks are where the engines' *flag* handling already diverges (A1).
    let erased = b"\x1b[HXXXXXXXXXX\x1b[1;1H\x1b[41m\x1b[3X\x1b[1;8H\x1b[41mZ";
    let ink = three_ink_classes(erased, 0);
    for (engine, row) in [("mt", &ink.mt), ("rio", &ink.rio), ("wez", &ink.wez)] {
        assert_eq!(row[0], row[7], "{engine}: an erased cell and a written one differ in ink");
        assert_ne!(row[0], row[4], "{engine}: the erase reached further than three columns");
    }

    // **The B5 split, which is what "the B5 rule" in `MATRIX:270` actually names.** It is not
    // the matrix's own B5 row (ZWJ emoji clusters) — that reference does not resolve inside
    // the frozen documents — but `oracle-divergences.md`'s B5, cited in the code at
    // `screen.rs:303` as "(B5, 2026-08-15)": *an erase blanks with the background and nothing
    // else, while a scroll hands the whole pen through*. `Blank::background_only` is the erase
    // half and `Blank::new` the scroll half, and the split was measured, not reasoned —
    // carrying the pen onto every blanked cell put mt-core 13 296 cells wrong against both
    // reference engines. G19's claim is therefore about the background on **both** paths and
    // about the attributes on **one**, and both halves are asserted here.
    let erase_blank = three_attrs(b"\x1b[HXXXXXXXXXX\x1b[1;1H\x1b[1;4;41m\x1b[3X", 0, 0);
    assert_eq!(
        erase_blank.mt,
        Attrs::default(),
        "an erase carried the pen's attributes — that is the 13 296-cell mistake B5 undid"
    );

    let mut scrolled = fill.clone();
    scrolled.extend_from_slice(b"\x1b[1;4;41m\x1b[S");
    let scroll_blank = three_attrs(&scrolled, 0, SWEEP_ROWS - 1);
    assert!(scroll_blank.mt.bold && scroll_blank.mt.underline, "a scroll did not hand the pen through");
    let mut mine = Term::new(SWEEP_COLS, SWEEP_ROWS);
    mine.advance(&scrolled, 0);
    assert_ne!(
        mine.cell(0, SWEEP_ROWS - 1).expect("the scrolled-in row").bg,
        0,
        "the row a scroll exposed did not take the pen's background either"
    );

    // The witnesses on that same cell are the A1 family — `is_known_blank_pen_divergence` and
    // `is_pen_on_a_blank_the_witnesses_cleared`, both filed, both about the flag axes on a
    // blank. So the rule that applies is the consensus one, not equality: it is asserted that
    // they do not agree *against* us, which is a different and weaker claim than agreement,
    // and the weaker claim is the true one.
    assert!(
        !scroll_blank.ours_alone(),
        "the consensus rule now convicts us on a scrolled-in blank, which A1 records as \
         one-sided — {scroll_blank:?}"
    );
    println!(
        "G19 flag axes on a scrolled-in blank (the A1 boundary): mt {:?} rio {:?} wez {:?}",
        scroll_blank.mt, scroll_blank.rio, scroll_blank.wez
    );
}
