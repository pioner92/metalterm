//! Fuzzing and stress over the VT parser and the screen model.
//!
//! The child writes whatever it likes into [`Term::advance`] — `cat` on a binary, a TUI
//! killed mid-escape, `CSI 999999999 ; -1 H`, an 8-bit stream that is not UTF-8, a DCS
//! that never terminates. One panic on that path takes down every window in the process
//! and the user loses every shell, build and ssh session in all of them, so the bar is
//! not "it usually works": it is that the model still holds together afterwards.
//!
//! Deterministic. The default run walks a fixed span of seeds, so a failure here is the
//! same failure on the next machine. Replay one seed on its own with
//!
//! ```text
//! MT_FUZZ_SEED=12345 cargo test -p mt-core --test fuzz -- --nocapture
//! ```
//!
//! and set `MT_FUZZ_SEEDS` to widen the default sweep. The long soak is `#[ignore]`d;
//! run it with `cargo test -p mt-core --test fuzz -- --ignored --nocapture`.

use mt_core::{GridSource, Term, flags};
use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::sync::Once;

// ---------------------------------------------------------------- rng ------

/// splitmix64: seedable, deterministic, and short enough to live in the test rather
/// than become a dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        (self.next_u64() >> 16) as usize % n
    }

    fn between(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi.saturating_sub(lo).max(1))
    }

    fn byte(&mut self) -> u8 {
        self.next_u64() as u8
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

// ------------------------------------------------------------ the script ---

/// One thing a session does. Everything the parser can be driven to is a `Feed`, so the
/// shrinker only has to understand one shape; a resize is an API call and cannot be.
#[derive(Clone)]
enum Step {
    Feed(Vec<u8>),
    Resize(u16, u16),
    ResizeBounded(u16, u16),
    HistoryLimit(usize),
    ClearHistory,
    ClearScreenAndHistory,
    Theme(usize),
}

impl Step {
    fn describe(&self) -> String {
        match self {
            Step::Feed(b) => format!("feed {} bytes: \"{}\"", b.len(), escape(b, 220)),
            Step::Resize(c, r) => format!("resize({c}, {r})"),
            Step::ResizeBounded(c, r) => format!("resize_bounded({c}, {r})"),
            Step::HistoryLimit(n) => format!("set_history_limit({n})"),
            Step::ClearHistory => "clear_history()".into(),
            Step::ClearScreenAndHistory => "clear_screen_and_history()".into(),
            Step::Theme(t) => format!("set_theme({t})"),
        }
    }
}

fn escape(bytes: &[u8], cap: usize) -> String {
    let mut out = String::new();
    for &b in bytes.iter().take(cap) {
        match b {
            0x1b => out.push_str("\\e"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    if bytes.len() > cap {
        out.push_str(&format!("... (+{} bytes)", bytes.len() - cap));
    }
    out
}

// ------------------------------------------------------------ generators ---

/// Weighted towards what actually drives the parser into its deeper states: the
/// introducers, the separators, the digits, and enough real text and wide UTF-8 to keep
/// the grid doing something between escapes.
const BIASED: &[u8] = b"\x1b\x1b\x1b\x1b\x1b[[[[[;;;;0123456789?><!:$ \x07\x1b]]]PPPX^_\\\r\n\r\n\t\x08\x0b\x0c\x0e\x0f@ABCDEFGHJKLMPSTZ`abcdefghilmnpqrstuvwxyz \x9b\x9d\x90\x9c\x84\x85\x88\x8d\x7f\x80\xc3\xa9\xe4\xb8\xad\xf0\x9f\x98\x80\xcc\x81the quick brown fox";

/// Parameters no real program sends, and several that real programs do send wrong.
const PARAMS: &[&str] = &[
    "",
    "0",
    "1",
    "2",
    "8",
    "24",
    "80",
    "255",
    "256",
    "999",
    "32767",
    "65535",
    "65536",
    "4294967295",
    "999999999",
    "18446744073709551615",
    "-1",
    "+1",
    "00000000000000000001",
    "1:2:3",
    "38:2::255:0:0",
    "48:5:255",
];

/// Every CSI final this terminal is likely to see, plus a few it is not.
const CSI_FINALS: &[u8] = b"ABCDEFGHIJKLMPSTXZ@`abcdefghilmnpqrstuvwxy{|}~";
const CSI_PRIVATE: &[u8] = b"?><!=$";
const CSI_INTERMEDIATE: &[u8] = b" !\"#$%&'()*+,-./";

fn gen_bytes(rng: &mut Rng, out: &mut Vec<u8>) {
    match rng.below(12) {
        0 => {
            // Straight random bytes: `cat` on a binary.
            let n = rng.between(1, 300);
            for _ in 0..n {
                out.push(rng.byte());
            }
        }
        1..=3 => {
            let n = rng.between(1, 300);
            for _ in 0..n {
                out.push(*rng.pick(BIASED));
            }
        }
        4 | 5 => {
            for _ in 0..rng.between(1, 12) {
                gen_csi(rng, out);
            }
        }
        6 => gen_truncated(rng, out),
        7 | 8 => gen_utf8(rng, out),
        9 => gen_osc(rng, out),
        10 => gen_dcs(rng, out),
        _ => {
            // A plain escape by itself, and the two-byte escapes with no CSI at all.
            for _ in 0..rng.between(1, 20) {
                out.push(0x1b);
                out.push(*rng.pick(b"78DEHMNOPVWXZ\\]^_c=><() *+%#0BA5|}~"));
                if rng.below(3) == 0 {
                    out.push(*rng.pick(b"0B<>%@"));
                }
            }
        }
    }
}

fn gen_csi(rng: &mut Rng, out: &mut Vec<u8>) {
    out.push(0x1b);
    out.push(b'[');
    if rng.below(4) == 0 {
        out.push(*rng.pick(CSI_PRIVATE));
    }
    // Occasionally hand it far more parameters than any real program sends: vte caps
    // them, and what the model does with the overflow is exactly the question.
    let count = if rng.below(16) == 0 {
        rng.between(64, 400)
    } else {
        rng.below(5)
    };
    for i in 0..count {
        if i > 0 {
            out.push(b';');
        }
        out.extend_from_slice(rng.pick(PARAMS).as_bytes());
    }
    if rng.below(8) == 0 {
        out.push(*rng.pick(CSI_INTERMEDIATE));
    }
    out.push(*rng.pick(CSI_FINALS));
}

/// A sequence cut off part-way — a program killed mid-escape, or a read that split one.
fn gen_truncated(rng: &mut Rng, out: &mut Vec<u8>) {
    let mut whole = Vec::new();
    for _ in 0..rng.between(1, 6) {
        match rng.below(3) {
            0 => gen_csi(rng, &mut whole),
            1 => gen_osc(rng, &mut whole),
            _ => gen_dcs(rng, &mut whole),
        }
    }
    if whole.is_empty() {
        return;
    }
    let keep = rng.below(whole.len());
    out.extend_from_slice(&whole[..keep]);
}

/// UTF-8 that is invalid, overlong, surrogate, out of range, or cut mid-codepoint —
/// mixed with the valid wide and combining sequences that make the grid interesting.
const UTF8: &[&[u8]] = &[
    b"\xc3",                 // truncated 2-byte
    b"\xe2\x82",             // truncated 3-byte
    b"\xf0\x9f\x92",         // truncated 4-byte
    b"\xc0\xaf",             // overlong '/'
    b"\xe0\x80\xaf",         // overlong, 3 bytes
    b"\xf0\x82\x82\xac",     // overlong euro
    b"\xed\xa0\x80",         // UTF-16 surrogate D800
    b"\xed\xbf\xbf",         // surrogate DFFF
    b"\xf4\x90\x80\x80",     // past U+10FFFF
    b"\xf8\x88\x80\x80\x80", // 5-byte, never legal
    b"\xfe\xff",             // never legal
    b"\x80\x81\x82\x83",     // stray continuations
    b"\xc2",                 // lead with nothing after it
    b"\xe4\xb8\xad",         // 中, width 2
    b"\xf0\x9f\x98\x80",     // grinning face, width 2
    b"\xef\xbc\xa1",         // fullwidth A, width 2
    b"\xcc\x81",             // combining acute, width 0
    b"\xe2\x80\x8d",         // ZWJ
    b"\xef\xb8\x8f",         // variation selector 16
    b"\xc3\xa9",             // e-acute, width 1
    b"\xe2\x94\x80",         // box drawing
    b"\xef\xbf\xbd",         // replacement character
    b"\xe0\xa4\xa8\xe0\xa4\xbf",
];

fn gen_utf8(rng: &mut Rng, out: &mut Vec<u8>) {
    for _ in 0..rng.between(1, 120) {
        match rng.below(8) {
            0 => out.push(*rng.pick(b"\r\n\t ")),
            1 => out.push(rng.byte()),
            _ => out.extend_from_slice(rng.pick(UTF8)),
        }
    }
}

const OSC_NUMBERS: &[&str] = &[
    "0",
    "1",
    "2",
    "4",
    "7",
    "8",
    "9",
    "10",
    "11",
    "52",
    "104",
    "110",
    "133",
    "633",
    "777",
    "1337",
    "",
    "-1",
    "99999999999999999999",
    "abc",
];

fn gen_osc(rng: &mut Rng, out: &mut Vec<u8>) {
    out.push(0x1b);
    out.push(b']');
    out.extend_from_slice(rng.pick(OSC_NUMBERS).as_bytes());
    out.push(b';');
    // One in five is enormous. vte caps its own OSC buffer and the model has to survive
    // both the cap and the flood that reaches it.
    let n = if rng.below(5) == 0 {
        rng.between(4096, 70_000)
    } else {
        rng.between(0, 200)
    };
    for _ in 0..n {
        match rng.below(10) {
            0 => out.extend_from_slice(rng.pick(UTF8)),
            1 => out.push(*rng.pick(b";:=/\\?#%")),
            _ => out.push(rng.between(0x20, 0x7f) as u8),
        }
    }
    match rng.below(5) {
        0 => out.push(0x07),
        1 => out.extend_from_slice(b"\x1b\\"),
        2 => out.push(0x9c),
        3 => out.extend_from_slice(b"\x1b"), // ends mid-terminator
        _ => {}                              // never terminated at all
    }
}

fn gen_dcs(rng: &mut Rng, out: &mut Vec<u8>) {
    out.push(0x1b);
    out.push(b'P');
    for i in 0..rng.below(4) {
        if i > 0 {
            out.push(b';');
        }
        out.extend_from_slice(rng.pick(PARAMS).as_bytes());
    }
    if rng.below(3) == 0 {
        out.push(b'$');
    }
    out.push(*rng.pick(b"qp|~rstm{"));
    let n = if rng.below(5) == 0 {
        rng.between(2048, 40_000)
    } else {
        rng.between(0, 200)
    };
    for _ in 0..n {
        match rng.below(8) {
            0 => out.push(rng.byte()),
            _ => out.push(rng.between(0x20, 0x7f) as u8),
        }
    }
    match rng.below(4) {
        0 => out.extend_from_slice(b"\x1b\\"),
        1 => out.push(0x9c),
        2 => out.push(0x1b),
        _ => {}
    }
}

/// The dimensions worth reshaping into, one column and one row included: they are legal,
/// a window really can be dragged there, and every off-by-one lives at that edge.
const DIMS: &[(u16, u16)] = &[
    (1, 1),
    (1, 24),
    (80, 1),
    (2, 2),
    (3, 5),
    (20, 7),
    (80, 24),
    (200, 60),
    (40, 12),
    (0, 0),
    (5, 200),
    (u16::MAX, 1),
];

fn gen_op(rng: &mut Rng) -> Step {
    match rng.below(12) {
        0..=2 => {
            let (c, r) = *rng.pick(DIMS);
            Step::Resize(c, r)
        }
        3 | 4 => {
            let (c, r) = *rng.pick(DIMS);
            Step::ResizeBounded(c, r)
        }
        5 => Step::Feed(b"\x1b[?1049h".to_vec()),
        6 => Step::Feed(b"\x1b[?1049l".to_vec()),
        7 => Step::Feed(b"\x1bc".to_vec()), // RIS
        8 => Step::HistoryLimit(*rng.pick(&[0usize, 1, 2, 7, 64, 200])),
        9 => Step::ClearHistory,
        10 => Step::ClearScreenAndHistory,
        _ => Step::Theme(rng.below(14)),
    }
}

fn script(seed: u64, groups: usize) -> Vec<Step> {
    let mut rng = Rng::new(seed);
    let mut steps = Vec::with_capacity(groups * 4);
    for _ in 0..groups {
        // Three batches of bytes to one interleaved operation: the parser is the target,
        // and the operations are what a real session does around it.
        for _ in 0..3 {
            let mut bytes = Vec::new();
            gen_bytes(&mut rng, &mut bytes);
            steps.push(Step::Feed(bytes));
        }
        steps.push(gen_op(&mut rng));
    }
    steps
}

// ------------------------------------------------------------ invariants ---

struct Failure {
    /// What broke, stable under shrinking — the shrinker uses it to tell "still the same
    /// bug" from "now a different one".
    signature: String,
    detail: String,
}

fn fail(signature: &str, detail: String) -> Failure {
    Failure {
        signature: signature.to_string(),
        detail,
    }
}

/// Everything the model claims about itself, checked after every step.
///
/// `limit` is the scrollback limit currently set; `max_cols` the widest grid this run has
/// had, which is the most columns a history line can legitimately still be carrying.
fn check(term: &Term, limit: usize, max_cols: u16) -> Result<(), Failure> {
    let (cols, rows) = (term.cols(), term.rows());
    if cols == 0 || rows == 0 {
        return Err(fail(
            "empty-grid",
            format!("the grid collapsed to {cols}x{rows}"),
        ));
    }

    // The cursor is inside the grid.
    let (col, row) = term.cursor();
    if col >= cols || row >= rows {
        return Err(fail(
            "cursor-outside-grid",
            format!("cursor at ({col}, {row}) in a {cols}x{rows} grid"),
        ));
    }

    let screen = term.screen();
    let history = screen.scrollback_len();

    // Scrollback never exceeds its configured limit.
    if history > limit {
        return Err(fail(
            "scrollback-over-limit",
            format!("{history} lines of history against a limit of {limit}"),
        ));
    }

    // The alternate screen has no history.
    if term.is_alternate_screen() && history != 0 {
        return Err(fail(
            "alternate-has-history",
            format!("the alternate screen carries {history} lines of history"),
        ));
    }

    // Every live row has exactly `cols` cells, and no history line is wider than the
    // widest grid that could have produced it.
    for i in 0..history {
        let Some(line) = screen.line(i) else {
            return Err(fail(
                "missing-history-line",
                format!("history line {i} of {history} is not readable"),
            ));
        };
        if line.len() > max_cols {
            return Err(fail(
                "history-line-too-wide",
                format!(
                    "history line {i} holds {} columns, past the widest grid this run has had ({max_cols})",
                    line.len()
                ),
            ));
        }
    }
    for r in 0..rows {
        let Some(line) = screen.line(history + usize::from(r)) else {
            return Err(fail(
                "missing-live-row",
                format!("live row {r} of {rows} is not readable"),
            ));
        };
        if line.len() != cols {
            return Err(fail(
                "live-row-wrong-width",
                format!("live row {r} holds {} cells, not {cols}", line.len()),
            ));
        }
    }
    if screen.line(history + usize::from(rows)).is_some() {
        return Err(fail(
            "buffer-past-last-row",
            format!("a line exists past the last live row ({history} + {rows})"),
        ));
    }

    // A wide character's trailing cell is immediately after its lead, and never orphaned.
    for r in 0..rows {
        for c in 0..cols {
            let Some(cell) = term.cell(c, r) else {
                continue;
            };
            if cell.flags & flags::WIDE != 0 {
                let trail = c
                    .checked_add(1)
                    .filter(|t| *t < cols)
                    .and_then(|t| term.cell(t, r));
                if trail.is_none_or(|t| t.flags & flags::WIDE_TRAIL == 0) {
                    return Err(fail(
                        "wide-lead-without-trail",
                        format!(
                            "wide {:?} at ({c}, {r}) in a {cols}x{rows} grid has no trailing cell",
                            cell.ch
                        ),
                    ));
                }
            }
            if cell.flags & flags::WIDE_TRAIL != 0 {
                let lead = c.checked_sub(1).and_then(|l| term.cell(l, r));
                if lead.is_none_or(|l| l.flags & flags::WIDE == 0) {
                    return Err(fail(
                        "orphaned-wide-trail",
                        format!("a trailing cell at ({c}, {r}) follows no wide character"),
                    ));
                }
            }
        }
    }

    if screen.content_rows() > rows {
        return Err(fail(
            "content-rows-past-grid",
            format!("content_rows() is {} in {rows} rows", screen.content_rows()),
        ));
    }

    // Every absolute line the buffer says it holds can be read back.
    let range = term.line_range();
    let claimed = history as u64 + u64::from(rows);
    if range.end - range.start != claimed {
        return Err(fail(
            "line-range-wrong-length",
            format!(
                "line_range() spans {} lines, but the buffer holds {claimed}",
                range.end - range.start
            ),
        ));
    }
    for line in range.clone() {
        if term.absolute_line(line).is_none() {
            return Err(fail(
                "absolute-line-missing",
                format!("absolute_line({line}) is empty inside line_range() {range:?}"),
            ));
        }
    }

    // Row to absolute line and back, while the view is where a terminal spends its life.
    if screen.view_offset() == 0 {
        for r in 0..rows {
            let line = term.line_at_row(r);
            if term.viewport_row(line) != Some(r) {
                return Err(fail(
                    "row-line-roundtrip",
                    format!(
                        "row {r} maps to line {line}, which maps back to {:?}",
                        term.viewport_row(line)
                    ),
                ));
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------- replay ---

// A panic is an expected outcome here, so inside a replay the hook records it instead of
// printing it: the shrinker provokes hundreds on the way to a minimal case, and the one
// that matters is reported by hand at the end, with its file and line. Outside a replay —
// the test's own failure — the default hook still runs, or nothing would be printed.
thread_local! {
    static PANIC_INFO: RefCell<Option<String>> = const { RefCell::new(None) };
    static IN_REPLAY: RefCell<bool> = const { RefCell::new(false) };
}
static HOOK: Once = Once::new();

fn install_hook() {
    HOOK.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !IN_REPLAY.with(|f| *f.borrow()) {
                default(info);
                return;
            }
            let at = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_else(|| "unknown location".into());
            let what = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panicked".into());
            PANIC_INFO.with(|slot| *slot.borrow_mut() = Some(format!("{what} @ {at}")));
        }));
    });
}

fn run(steps: &[Step]) -> Result<(), Failure> {
    let mut term = Term::new(80, 24);
    let mut limit = 200usize;
    term.set_history_limit(limit);
    let mut max_cols = 80u16;
    let mut now = 0u32;

    for (i, step) in steps.iter().enumerate() {
        now = now.wrapping_add(17);
        match step {
            Step::Feed(bytes) => term.advance(bytes, now),
            Step::Resize(c, r) => {
                term.resize(*c, *r);
                max_cols = max_cols.max((*c).max(1));
            }
            Step::ResizeBounded(c, r) => {
                term.resize_bounded(*c, *r);
                max_cols = max_cols.max((*c).max(1));
            }
            Step::HistoryLimit(n) => {
                limit = *n;
                term.set_history_limit(*n);
            }
            Step::ClearHistory => term.clear_history(),
            Step::ClearScreenAndHistory => term.clear_screen_and_history(),
            Step::Theme(t) => term.set_theme(mt_core::THEMES[*t % mt_core::THEMES.len()]),
        }
        check(&term, limit, max_cols).map_err(|f| Failure {
            signature: f.signature,
            detail: format!("step {i}: {}\n      after {}", f.detail, step.describe()),
        })?;
    }
    Ok(())
}

fn replay(steps: &[Step]) -> Result<(), Failure> {
    install_hook();
    PANIC_INFO.with(|slot| *slot.borrow_mut() = None);
    IN_REPLAY.with(|f| *f.borrow_mut() = true);
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| run(steps)));
    IN_REPLAY.with(|f| *f.borrow_mut() = false);
    match outcome {
        Ok(result) => result,
        Err(_) => {
            let detail = PANIC_INFO
                .with(|slot| slot.borrow_mut().take())
                .unwrap_or_else(|| "panicked with no hook information".into());
            let at = detail.split(" @ ").nth(1).unwrap_or("unknown").to_string();
            Err(Failure {
                signature: format!("panic@{at}"),
                detail: format!("panicked: {detail}"),
            })
        }
    }
}

// -------------------------------------------------------------- shrinking --

/// How many replays a minimisation may cost. Only ever paid on a failure, and a bounded
/// budget is what keeps a broken build from turning into a hung one.
const SHRINK_BUDGET: usize = 4000;

fn still_fails(steps: &[Step], signature: &str, budget: &mut usize) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    replay(steps).is_err_and(|f| f.signature == signature)
}

/// Delta-debugs a failing script down to something a person can read: whole steps first,
/// then the bytes inside each remaining `Feed`.
fn shrink(steps: &[Step], signature: &str) -> Vec<Step> {
    let mut best = steps.to_vec();
    let mut budget = SHRINK_BUDGET;

    let mut progress = true;
    while progress && budget > 0 {
        progress = false;
        let mut i = 0;
        while i < best.len() && budget > 0 {
            let mut trial = best.clone();
            trial.remove(i);
            if still_fails(&trial, signature, &mut budget) {
                best = trial;
                progress = true;
            } else {
                i += 1;
            }
        }
    }

    for i in 0..best.len() {
        let Step::Feed(bytes) = &best[i] else {
            continue;
        };
        let mut current = bytes.clone();
        let mut chunk = current.len().div_ceil(2).max(1);
        while chunk > 0 && budget > 0 {
            let mut at = 0;
            while at < current.len() && budget > 0 {
                let mut trial_bytes = current.clone();
                let end = (at + chunk).min(trial_bytes.len());
                trial_bytes.drain(at..end);
                let mut trial = best.clone();
                trial[i] = Step::Feed(trial_bytes.clone());
                if still_fails(&trial, signature, &mut budget) {
                    current = trial_bytes;
                } else {
                    at += chunk;
                }
            }
            if chunk == 1 {
                break;
            }
            chunk /= 2;
        }
        best[i] = Step::Feed(current);
    }

    best
}

fn report(seed: u64, steps: &[Step], failure: &Failure) -> String {
    let minimal = shrink(steps, &failure.signature);
    let mut out = String::new();
    out.push_str(&format!(
        "\n=== mt-core fuzz failure ===\n  seed:      {seed}\n  replay:    MT_FUZZ_SEED={seed} cargo test -p mt-core --test fuzz -- --nocapture\n  invariant: {}\n  detail:    {}\n  minimised to {} step(s), from {}:\n",
        failure.signature,
        failure.detail,
        minimal.len(),
        steps.len()
    ));
    for step in &minimal {
        out.push_str(&format!("    {}\n", step.describe()));
    }
    out
}

// ------------------------------------------------------------- the tests ---

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn fuzz(seeds: impl Iterator<Item = u64>, groups: usize) {
    // `MT_FUZZ_SURVEY=1` keeps going past the first failure and reports one minimised
    // case per distinct invariant, which is what a triage pass wants; the default stops
    // dead, which is what a build wants.
    let survey = std::env::var_os("MT_FUZZ_SURVEY").is_some();
    let mut seen: Vec<String> = Vec::new();

    for seed in seeds {
        let steps = script(seed, groups);
        let Err(failure) = replay(&steps) else {
            continue;
        };
        if !survey {
            panic!("{}", report(seed, &steps, &failure));
        }
        if !seen.contains(&failure.signature) {
            seen.push(failure.signature.clone());
            eprintln!("{}", report(seed, &steps, &failure));
        }
    }

    assert!(
        seen.is_empty(),
        "{} distinct invariant failures: {seen:?}",
        seen.len()
    );
}

/// The default sweep. Short on purpose: a safety net nobody runs is not one.
#[test]
fn parser_survives_whatever_the_child_writes() {
    if let Ok(seed) = std::env::var("MT_FUZZ_SEED") {
        let seed: u64 = seed.trim().parse().expect("MT_FUZZ_SEED must be a number");
        eprintln!("replaying MT_FUZZ_SEED={seed}");
        fuzz(std::iter::once(seed), env_usize("MT_FUZZ_GROUPS", 8));
        return;
    }
    let seeds = env_usize("MT_FUZZ_SEEDS", 64) as u64;
    fuzz(1..=seeds, 8);
}

/// The long soak. Run it before a release, or after touching the parser:
/// `cargo test -p mt-core --test fuzz -- --ignored --nocapture`
#[test]
#[ignore = "soak: minutes, not seconds"]
fn parser_soak() {
    let seeds = env_usize("MT_FUZZ_SEEDS", 20_000) as u64;
    eprintln!("soaking {seeds} seeds");
    fuzz(1_000_000..1_000_000 + seeds, 16);
}

// ---------------------------------------------------------------- stress ---

/// macOS reports `ru_maxrss` in bytes, Linux in kilobytes. A high-water mark, so only
/// the growth across a test means anything — and only with `--test-threads=1`.
fn max_rss_bytes() -> u64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return 0;
    }
    let raw = usage.ru_maxrss as u64;
    if cfg!(target_os = "macos") {
        raw
    } else {
        raw * 1024
    }
}

/// A ceiling, not the exact figure: `Cell` is crate-private, so this cannot be
/// `size_of::<Cell>()` and has to be kept in step by hand.
///
/// Twelve bytes: three packed words preserve exact scalar, RGB, flags and write state.
const CELL_BYTES: usize = 12;

fn history_bytes(term: &Term) -> usize {
    term.screen().scrollback_cells() * CELL_BYTES
        + term.screen().mark_storage_bytes()
        + term.screen().cluster_storage_bytes()
        + term.screen().history_cluster_storage_bytes()
        + term.screen().cluster_payload_bytes()
}

/// 16 MB of output through a 2 000-line scrollback — about twelve times what the limit
/// can hold. The limit is a memory ceiling, and this is the shape of output that finds
/// out whether it is really one.
#[test]
fn sustained_output_stays_inside_the_scrollback_limit() {
    const LIMIT: usize = 2_000;
    let mut term = Term::new(120, 40);
    term.set_history_limit(LIMIT);

    let before = max_rss_bytes();
    let mut line = Vec::with_capacity(4096);
    for i in 0..40u32 {
        line.extend_from_slice(format!("line {i:08} ").as_bytes());
    }
    line.push(b'\r');
    line.push(b'\n');

    let mut written = 0usize;
    let mut now = 0u32;
    // Through the batch boundary `Session::pump` uses. The model now bounds a bare term's
    // rewrite vector at the repaint threshold too, but the RAM stand must still reproduce
    // the shipped lifecycle rather than rely on that second line of defence.
    while written < 16 * 1024 * 1024 {
        now = now.wrapping_add(8);
        term.begin_batch();
        term.advance(&line, now);
        term.finish_batch();
        written += line.len();
    }

    assert!(
        term.screen().scrollback_len() <= LIMIT,
        "scrollback grew to {} lines past a limit of {LIMIT}",
        term.screen().scrollback_len()
    );
    let held = history_bytes(&term);
    let ceiling = LIMIT * 120 * CELL_BYTES;
    assert!(
        held <= ceiling,
        "history holds {held} bytes, past the {ceiling} the limit allows"
    );
    let growth = max_rss_bytes().saturating_sub(before);
    eprintln!(
        "sustained output: {} MB written, {} lines of history, {} KB of cells, RSS +{} KB",
        written / (1024 * 1024),
        term.screen().scrollback_len(),
        held / 1024,
        growth / 1024
    );
    // Printed, not asserted. `getrusage` reports the whole **process**, so what lands here
    // depends on what else ran in this binary — which is why the figures below name their
    // condition. Measured at `1c012b5` + this stand fix, release, `--test-threads=1`, load
    // < 2.3 with no other build (R9i): **+3 184 KB** with the whole file and **+3 952 KB**
    // with this test alone, both min of six, spreads 0.5% / 1.2%.
    //
    // The pair this replaces — **+68 496 KB** whole file / **+71 848 KB** alone — was taken
    // while the loop above skipped the batch boundary, and 65 288 KB of it was
    // `batch_rewrites` itself: 16 713 840 held u32 indices, counted by
    // `Screen::batch_rewrite_count` (R9i re-measured both sides back to back, METHOD §7:
    // the pristine stand still reads +68 496 whole-file, median of six, spread 0.02%).
    // Those figures measured the harness, not the engine — R9d-03. Earlier history of the
    // same number: session 15 recorded +71 344 / +71 808 KB (THR-17), session R2 reproduced
    // it, and the pre-`--test-threads=1` pair was +4272 alone / +651152 beside the others.
    // A bare figure in a comment is what produced this drift, so: a number here without its
    // condition and a commit is not a measurement (backlog R2x-08).
    //
    // The number that does not move is the model's own accounting — **4367 KB of cells**,
    // identical in every run — and it is what the ceiling above asserts, because it is what
    // the scrollback limit actually promises.
    //
    // Run `cargo test -p mt-core --test fuzz -- --test-threads=1 --nocapture` to read the
    // RSS figure for real.
}

/// One logical line of 4 MB with no newline in it, into an 80-column grid. Autowrap turns
/// it into 52 000 display lines, and the scrollback limit is the only thing between that
/// and the heap.
#[test]
fn one_line_far_longer_than_the_grid() {
    const LIMIT: usize = 500;
    let mut term = Term::new(80, 24);
    term.set_history_limit(LIMIT);

    let chunk = vec![b'x'; 64 * 1024];
    for i in 0..64 {
        term.advance(&chunk, i * 8);
    }

    assert!(
        term.screen().scrollback_len() <= LIMIT,
        "one unbroken line put {} lines into a {LIMIT}-line scrollback",
        term.screen().scrollback_len()
    );
    // Every row of it wrapped, so the whole thing is still one logical line.
    let history = term.screen().scrollback_len();
    assert!(history > 0, "4 MB of text left no history at all");
    for i in 0..history {
        assert!(
            term.screen().line(i).is_some_and(|l| l.wrapped()),
            "history line {i} of an unbroken 4 MB line is not marked wrapped"
        );
    }
    check(&term, LIMIT, 80).map_err(|f| f.detail).unwrap();
}

/// Fill the scrollback exactly to its limit, then keep going. The oldest line has to fall
/// off, the count has to stop dead on the limit, and the newest line has to be there.
#[test]
fn scrollback_fills_to_its_limit_and_then_stops() {
    const LIMIT: usize = 300;
    let mut term = Term::new(40, 10);
    term.set_history_limit(LIMIT);

    for i in 0..LIMIT as u32 * 4 {
        term.advance(format!("row-{i:06}\r\n").as_bytes(), i);
        assert!(
            term.screen().scrollback_len() <= LIMIT,
            "scrollback reached {} at line {i}",
            term.screen().scrollback_len()
        );
    }
    assert_eq!(
        term.screen().scrollback_len(),
        LIMIT,
        "a scrollback fed four times its limit did not fill"
    );

    // The oldest line kept is the newest minus the limit, not the first line written.
    let mut text = String::new();
    term.screen()
        .line(0)
        .expect("the oldest history line")
        .write_text(0, 40, &mut text);
    assert!(
        !text.starts_with("row-000000"),
        "the first line written is still in a scrollback that overflowed: {text:?}"
    );

    // Lowering the limit under a full scrollback must drop lines immediately.
    term.set_history_limit(10);
    assert!(
        term.screen().scrollback_len() <= 10,
        "lowering the limit left {} lines behind",
        term.screen().scrollback_len()
    );
    check(&term, 10, 40).map_err(|f| f.detail).unwrap();
}

/// Output and reshaping at the same time — a window being dragged while a build scrolls.
/// Every rewrap walks the history, so this is also where a reflow bug at an edge shows up.
#[test]
fn rapid_resizes_during_output() {
    const LIMIT: usize = 400;
    let mut term = Term::new(80, 24);
    term.set_history_limit(LIMIT);
    let mut max_cols = 80u16;

    let mut rng = Rng::new(0xD1CE_5EED);
    for i in 0..600u32 {
        term.advance(
            format!("a line of build output number {i} that is long enough to wrap somewhere near the middle of a narrow window\r\n").as_bytes(),
            i * 4,
        );
        let (c, r) = *rng.pick(DIMS);
        if i % 2 == 0 {
            term.resize_bounded(c, r);
        } else {
            term.resize(c, r);
        }
        max_cols = max_cols.max(c.max(1));
        check(&term, LIMIT, max_cols)
            .map_err(|f| format!("resize {i} to ({c}, {r}): {}", f.detail))
            .unwrap();
    }
}

/// Wide characters against the two edges that break them: a one-column grid, where no
/// wide character fits at all, and a rewrap that lands a pair on a boundary.
#[test]
fn wide_characters_survive_every_width() {
    let mut term = Term::new(80, 24);
    term.set_history_limit(200);
    let mut max_cols = 80u16;
    let text = "中文abc日本語x😀y漢字\u{0301}\r\n".repeat(20);

    for cols in [1u16, 2, 3, 4, 5, 7, 8, 40, 81, 200] {
        term.resize(cols, 24);
        max_cols = max_cols.max(cols);
        term.advance(text.as_bytes(), cols as u32);
        check(&term, 200, max_cols)
            .map_err(|f| format!("at {cols} columns: {}", f.detail))
            .unwrap();
    }
}

/// S064 absorbs the complete S021 one-column lifecycle. Every operation is intentionally
/// followed by the general grid invariant so a transient orphan lead/trail is observable.
#[test]
fn s064_wide_graphemes_survive_one_column_lifecycles() {
    // The crate-private `Cell` layout is asserted directly by the full mt-core unit gate;
    // keep this integration-test accounting constant pinned to the same contract.
    assert_eq!(CELL_BYTES, 12);

    for bytes in [
        "😀".as_bytes(),
        "X\x1b[1;1H😀".as_bytes(),
        "\x1b[?7l😀".as_bytes(),
        "❤️́".as_bytes(),
    ] {
        let mut term = Term::new(1, 3);
        term.advance(b"\x1b[?2027h", 0);
        term.advance(bytes, 1);
        check(&term, 200, 1)
            .map_err(|failure| failure.detail)
            .unwrap();
    }

    for edit in [
        b"\x1b[@".as_slice(),
        b"\x1b[P",
        b"\x1b[X",
        b"\x1b[K",
        b"\x1b[2J",
    ] {
        let mut term = Term::new(2, 3);
        term.advance(b"\x1b[?2027h", 0);
        term.advance("❤️".as_bytes(), 1);
        term.resize(1, 3);
        check(&term, 200, 2)
            .map_err(|failure| failure.detail)
            .unwrap();
        term.advance(b"\x1b[1;1H", 2);
        term.advance(edit, 3);
        check(&term, 200, 2)
            .map_err(|failure| failure.detail)
            .unwrap();
        term.resize(2, 3);
        check(&term, 200, 2)
            .map_err(|failure| failure.detail)
            .unwrap();
    }

    let mut history = Term::new(2, 2);
    history.set_history_limit(8);
    history.advance(b"\x1b[?2027h", 0);
    history.advance("😀\r\nX\r\nY".as_bytes(), 1);
    history.resize(1, 2);
    check(&history, 8, 2)
        .map_err(|failure| failure.detail)
        .unwrap();
    history.resize(2, 2);
    check(&history, 8, 2)
        .map_err(|failure| failure.detail)
        .unwrap();
}

// ----------------------------------------------------------- regressions ---
//
// Each of these is a case the fuzzer above found and the shrinker cut down. They are
// kept as named tests because a seed is not a specification: a seed only reproduces the
// bug until the generator changes, and these say what actually has to hold.

/// A wide character redrawn one column across from the one already there — any CJK or
/// emoji line a program repaints shifted — used to leave the old pair's second column
/// behind. An orphaned continuation draws no glyph but still owns its column, so the
/// line came out with a hole in it and selection stopped one cell short.
#[test]
fn a_wide_character_over_a_pair_at_an_offset_leaves_no_orphan() {
    let mut term = Term::new(20, 4);
    term.advance("\u{4e2d}\u{4e2d}".as_bytes(), 1);
    term.advance("\rx\u{4e2d}".as_bytes(), 2);

    // x at 0, the new 中 across 1 and 2. Column 3 held the old pair's trail: it must go.
    assert!(
        term.cell(3, 0).is_none(),
        "column 3 still holds {:?} after the pair that owned it was overwritten",
        term.cell(3, 0).map(|c| (c.ch, c.flags))
    );
    check(&term, 200, 20).map_err(|f| f.detail).unwrap();
}

/// A line ending in a wide character had its trailing cell trimmed off on the way into
/// history, so a later rewrap brought the lead back alone — a double-width glyph drawn
/// over whatever the reflow packed in beside it.
#[test]
fn a_wide_character_at_the_end_of_a_line_keeps_its_trail_through_a_rewrap() {
    let mut term = Term::new(2, 2);
    term.set_history_limit(200);
    term.advance("\u{1f600}\u{1f600}\u{1f600}".as_bytes(), 1);
    term.resize_bounded(40, 12);

    let lead = term.cell(0, 0).expect("the first emoji");
    assert_ne!(lead.flags & flags::WIDE, 0, "the lead lost its wide flag");
    let trail = term.cell(1, 0).expect("the emoji's continuation column");
    assert_ne!(
        trail.flags & flags::WIDE_TRAIL,
        0,
        "the rewrap brought a wide character back without its trailing cell"
    );
    check(&term, 200, 40).map_err(|f| f.detail).unwrap();
}

/// The alternate screen is truncated on a resize rather than rewrapped, and the
/// truncation cut a wide character in half: narrowing the window by one column while
/// `vim` had CJK against the right edge left the lead behind with nowhere to put its
/// second column. The primary screen's rewrap drops such a pair; this is the same rule
/// for the canvas.
#[test]
fn narrowing_the_alternate_screen_does_not_cut_a_wide_character_in_half() {
    let mut term = Term::new(20, 4);
    term.advance(b"\x1b[?1049h", 1); // a full-screen program takes over
    // Eight columns of ASCII, then a wide character across columns 18 and 19.
    term.advance("\x1b[1;19H\u{4e2d}".as_bytes(), 2);
    assert!(
        term.cell(18, 0).is_some_and(|c| c.flags & flags::WIDE != 0),
        "the wide character did not land against the right edge"
    );

    term.resize(19, 4);
    assert!(
        term.cell(18, 0).is_none_or(|c| c.flags & flags::WIDE == 0),
        "column 18 is still a wide lead after the column holding its trail was cut away"
    );
    check(&term, 200, 20).map_err(|f| f.detail).unwrap();
}

/// Changing the scrollback limit while a full-screen program is up used to set it on the
/// alternate screen — which keeps no history at all — and leave the parked primary, the
/// only buffer that has any, at whatever it was. The setting was silently lost for the
/// rest of the session.
#[test]
fn a_scrollback_limit_set_under_the_alternate_screen_reaches_the_primary() {
    let mut term = Term::new(20, 4);
    term.set_history_limit(1000);
    term.advance(b"\x1b[?1049h", 1); // a full-screen program takes over
    term.set_history_limit(8); // the user changes the setting while it is up
    term.advance(b"\x1b[?1049l", 2); // and it exits

    for i in 0..200u32 {
        term.advance(format!("line {i}\r\n").as_bytes(), 3 + i);
    }
    assert!(
        term.screen().scrollback_len() <= 8,
        "the primary kept {} lines against a limit of 8 set while the alternate screen was up",
        term.screen().scrollback_len()
    );
}
