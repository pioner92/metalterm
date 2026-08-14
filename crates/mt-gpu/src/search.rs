//! Buffer search, and the three switches `Search Panel.dc.html`'s `Options` exposes.
//!
//! `Options` is the variant that puts `case · regex · word` on the panel itself:
//! "everything is one click, nothing is hidden in a menu". That makes the matcher the
//! feature — the panel is just three toggles over what this module does.
//!
//! The regex is written here rather than taken from a crate. This workspace has no
//! general-purpose third-party dependency at all — only the platform bindings — and the
//! subset a buffer search needs is small enough to be worth keeping that way. It is the
//! same call the atlas makes when it synthesises box drawing instead of trusting a font.

use std::ops::Range;

/// The most matches the cached half of a sweep will hold. A one-character query over a
/// full 50 000-line scrollback would otherwise be a list with no bound at all.
const HISTORY_CAP: usize = 2048;

/// The same for the mutable tail. Capped separately so a common query cannot let history
/// starve the on-screen matches, which are the only ones that produce geometry.
const LIVE_CAP: usize = 2048;

/// The three switches, in the order the panel draws them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchOptions {
    /// `Aa` — off means the ASCII-insensitive compare this build has always done.
    pub case: bool,
    /// `.*` — the query is a pattern rather than a literal.
    pub regex: bool,
    /// `word` — the match must not touch a word character on either side.
    pub word: bool,
}

/// One compiled query. Built once per keystroke, then run over every row.
#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    /// Nothing to look for — an empty query matches nothing rather than everything.
    Empty,
    Literal(Vec<char>),
    Regex(Vec<Node>),
}

/// The supported regex vocabulary.
///
/// Deliberately small: alternation and capture groups are absent because a buffer search
/// has nowhere to put a capture and no way to show which branch won. Everything here is
/// something a user typing into a find bar reaches for.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// `.` — any character except a line break, which cannot occur inside a row anyway.
    Any,
    Char(char),
    /// `[abc]`, `[^abc]`, `[a-z]`.
    Class { negated: bool, ranges: Vec<(char, char)> },
    /// `\d`, `\w`, `\s` and their negations.
    Digit(bool),
    Word(bool),
    Space(bool),
    /// The preceding node, repeated. `min` is 0 or 1; `max` is `None` for unbounded.
    Repeat { node: Box<Node>, min: u32, max: Option<u32> },
    /// `^` and `$`, anchored to the row rather than the buffer.
    Start,
    End,
}

impl Pattern {
    /// Compiles a query. An unparseable pattern falls back to a literal search rather
    /// than matching nothing — a half-typed `[` is a normal state of a live find bar,
    /// and blanking the results on every keystroke through it would be unusable.
    #[must_use]
    pub fn compile(query: &str, options: SearchOptions) -> Self {
        if query.is_empty() {
            return Self::Empty;
        }
        if !options.regex {
            return Self::Literal(query.chars().collect());
        }
        parse(query).map_or_else(|| Self::Literal(query.chars().collect()), Self::Regex)
    }
}

/// Parses the supported subset. Returns `None` on anything malformed.
fn parse(query: &str) -> Option<Vec<Node>> {
    let chars: Vec<char> = query.chars().collect();
    let mut out: Vec<Node> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let node = match chars[i] {
            '.' => {
                i += 1;
                Node::Any
            }
            '^' => {
                i += 1;
                Node::Start
            }
            '$' => {
                i += 1;
                Node::End
            }
            '[' => {
                let (node, next) = parse_class(&chars, i)?;
                i = next;
                node
            }
            '\\' => {
                let c = *chars.get(i + 1)?;
                i += 2;
                match c {
                    'd' => Node::Digit(false),
                    'D' => Node::Digit(true),
                    'w' => Node::Word(false),
                    'W' => Node::Word(true),
                    's' => Node::Space(false),
                    'S' => Node::Space(true),
                    other => Node::Char(other),
                }
            }
            // A quantifier with nothing to quantify is malformed, not a literal: `*ab`
            // is a typo, and treating it as text would silently search for the wrong
            // thing.
            '*' | '+' | '?' => return None,
            c => {
                i += 1;
                Node::Char(c)
            }
        };

        // A quantifier binds to the node just parsed.
        let node = match chars.get(i) {
            Some('*') => {
                i += 1;
                Node::Repeat { node: Box::new(node), min: 0, max: None }
            }
            Some('+') => {
                i += 1;
                Node::Repeat { node: Box::new(node), min: 1, max: None }
            }
            Some('?') => {
                i += 1;
                Node::Repeat { node: Box::new(node), min: 0, max: Some(1) }
            }
            _ => node,
        };
        out.push(node);
    }
    (!out.is_empty()).then_some(out)
}

fn parse_class(chars: &[char], start: usize) -> Option<(Node, usize)> {
    let mut i = start + 1;
    let negated = chars.get(i) == Some(&'^');
    if negated {
        i += 1;
    }
    let mut ranges = Vec::new();
    while i < chars.len() && chars[i] != ']' {
        let lo = if chars[i] == '\\' {
            i += 1;
            *chars.get(i)?
        } else {
            chars[i]
        };
        i += 1;
        // `a-z`, but a trailing `-` before `]` is a literal hyphen.
        if chars.get(i) == Some(&'-') && chars.get(i + 1).is_some_and(|c| *c != ']') {
            let hi = chars[i + 1];
            ranges.push((lo, hi));
            i += 2;
        } else {
            ranges.push((lo, lo));
        }
    }
    // Unterminated: the user is still typing it.
    if i >= chars.len() {
        return None;
    }
    (!ranges.is_empty()).then_some((Node::Class { negated, ranges }, i + 1))
}

fn same(a: char, b: char, case: bool) -> bool {
    if case { a == b } else { a.eq_ignore_ascii_case(&b) }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn matches_one(node: &Node, c: char, case: bool) -> bool {
    match node {
        Node::Any => true,
        Node::Char(want) => same(c, *want, case),
        Node::Class { negated, ranges } => {
            let inside = ranges.iter().any(|(lo, hi)| {
                if case {
                    c >= *lo && c <= *hi
                } else {
                    let c = c.to_ascii_lowercase();
                    let (lo, hi) = (lo.to_ascii_lowercase(), hi.to_ascii_lowercase());
                    c >= lo && c <= hi
                }
            });
            inside != *negated
        }
        Node::Digit(neg) => c.is_ascii_digit() != *neg,
        Node::Word(neg) => is_word(c) != *neg,
        Node::Space(neg) => c.is_whitespace() != *neg,
        // Anchors and repeats are handled by the walker, never by a single-character test.
        Node::Repeat { .. } | Node::Start | Node::End => false,
    }
}

/// Backtracking steps one line may spend before the walk gives up on it.
///
/// The walk is a backtracker, and the old claim above this function — "bounded by the row
/// width, so quadratic rather than exponential" — was wrong. Alternation is not what makes
/// a backtracker explode; **adjacent quantifiers** are. `a*a*a*a*b` over a row of `a`s
/// splits the run every way it can: measured in release on one 80-column line, `a*a*b`
/// takes 0.9 ms, three take 25 ms, four take 331 ms and five take 4.79 s — about 14× per
/// added quantifier, times up to 50 000 lines, on the thread that also services input. A
/// nine-character query in the find bar froze every window with no way to cancel it.
///
/// 50 000 steps keeps the worst line well under a millisecond. A line that hits the cap is
/// reported as unfinished rather than as "no match", so the panel says it is still counting
/// instead of presenting a wrong total as settled.
const MATCH_STEPS: u32 = 50_000;

/// Matches `nodes` against `line[at..]`, returning the end index of the match.
///
/// `steps` is the remaining budget, shared across the whole attempt; it reaching zero is
/// how a pathological pattern stops rather than how it finishes.
fn walk(nodes: &[Node], line: &[char], at: usize, case: bool, steps: &mut u32) -> Option<usize> {
    let Some((first, rest)) = nodes.split_first() else {
        return Some(at);
    };
    if *steps == 0 {
        return None;
    }
    *steps -= 1;
    match first {
        Node::Start => (at == 0)
            .then(|| walk(rest, line, at, case, steps))
            .flatten(),
        Node::End => (at == line.len())
            .then(|| walk(rest, line, at, case, steps))
            .flatten(),
        Node::Repeat { node, min, max } => {
            // Consume greedily, then give back until the tail fits.
            let limit = max.unwrap_or(u32::MAX);
            let mut taken = 0u32;
            let mut end = at;
            while taken < limit && end < line.len() && matches_one(node, line[end], case) {
                end += 1;
                taken += 1;
            }
            while taken + 1 > *min {
                if let Some(done) = walk(rest, line, end, case, steps) {
                    return Some(done);
                }
                if taken == 0 || *steps == 0 {
                    break;
                }
                taken -= 1;
                end -= 1;
            }
            None
        }
        node => (at < line.len() && matches_one(node, line[at], case))
            .then(|| walk(rest, line, at + 1, case, steps))
            .flatten(),
    }
}

/// `word`: the span must not touch a word character on either side.
fn word_bounded(line: &[char], start: usize, end: usize) -> bool {
    let before = start == 0 || !is_word(line[start - 1]);
    let after = end >= line.len() || !is_word(line[end]);
    before && after
}

/// Walks one logical line, reporting every match as a half-open `[start, end)` in columns.
///
/// `push` answers whether to keep going, so a cap is a hard stop rather than a filter
/// applied to a list that was already built.
/// Returns whether the line was searched to the end. `false` means the pattern spent its
/// backtracking budget here, so the hits reported are a floor and the caller must not
/// present its total as settled.
fn scan_line(
    pattern: &Pattern,
    options: SearchOptions,
    line: &[char],
    mut push: impl FnMut(usize, usize) -> bool,
) -> bool {
    // One budget for the whole line, not one per starting column: a pattern that is
    // pathological at column 0 is pathological at column 1 too, and a per-column budget
    // would multiply the worst case by the row width again.
    let mut steps = MATCH_STEPS;
    let mut col = 0usize;
    while col < line.len() {
        if steps == 0 {
            return false;
        }
        let end = match pattern {
            Pattern::Empty => None,
            Pattern::Literal(query) => {
                let fits = col + query.len() <= line.len();
                (fits
                    && query
                        .iter()
                        .enumerate()
                        .all(|(i, want)| same(line[col + i], *want, options.case)))
                .then_some(col + query.len())
            }
            Pattern::Regex(nodes) => walk(nodes, line, col, options.case, &mut steps),
        };
        match end {
            // A zero-width match (`a*` against nothing) would loop forever here.
            Some(end) if end > col => {
                if !options.word || word_bounded(line, col, end) {
                    if !push(col, end) {
                        return true;
                    }
                    col = end;
                    continue;
                }
                col += 1;
            }
            _ => col += 1,
        }
    }
    true
}

/// One hit, in the model's **absolute** line numbering.
///
/// Absolute for the reason `SelectionPoint` is: a viewport row names whatever happens to
/// be on screen when it is read, and a match found in history has to survive both the
/// scroll that goes to look at it and the output arriving underneath it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    /// The absolute display line the run starts on.
    pub line: u64,
    pub col: u16,
    /// Columns. A run on a wrapped logical line carries on across the display lines after
    /// `line`, so this may exceed the grid width.
    pub len: u32,
}

impl Match {
    /// Ordering key, and the identity the walked-to match is remembered by: an index into
    /// a set that grows as the scan progresses names different text each frame.
    #[must_use]
    pub const fn key(self) -> (u64, u16) {
        (self.line, self.col)
    }
}

/// The buffer a [`Scan`] walks: absolute display lines, in the numbering
/// `Term::absolute_line` speaks.
///
/// A trait rather than a `&Term` so the driver is testable without a pty, and so the
/// split that makes a whole-buffer search affordable — a cached sweep over immutable
/// history, a rescan of the mutable tail — is stated in one place.
pub trait LineSource {
    fn cols(&self) -> u16;

    /// The lines that can be read, `[start, end)`.
    fn lines(&self) -> Range<u64>;

    /// The first line whose content can still change: live row 0, walked back over any
    /// history line the live screen's first row is the continuation of. The walk-back is
    /// what keeps the cache boundary on a *logical* line — a wrap straddling it would
    /// otherwise be half cached and half rescanned, and the match across it lost.
    fn live_start(&self) -> u64;

    /// Whether a full-screen program owns the buffer. Its rows are numbered in the parked
    /// primary's space, so a cached history match would alias straight onto them.
    fn alternate(&self) -> bool;

    /// **Appends** exactly [`Self::cols`] characters of `line`, blank past its end, and
    /// answers whether the line wraps into the next. `None` past the end of the buffer.
    fn read_line(&self, line: u64, out: &mut Vec<char>) -> Option<bool>;
}

// Only a test double (a bare model value with no `Session` around it) needs this one —
// every real caller already has a `Session`, and `mt-gpu/tests/seam.rs` holds it so.
// Hand-kept identical to `impl LineSource for Session` below, method for method — a fix
// to one (`live_start`'s walk-back, especially) belongs in both.
#[cfg(test)]
impl LineSource for mt_core::Term {
    fn cols(&self) -> u16 {
        mt_core::GridSource::cols(self)
    }

    fn lines(&self) -> Range<u64> {
        self.line_range()
    }

    fn live_start(&self) -> u64 {
        let range = self.line_range();
        let rows = u64::from(mt_core::GridSource::rows(self));
        let mut start = range.end.saturating_sub(rows).max(range.start);
        // Bounded by a screenful: the walk is `O(1)` a step, but a logical line longer
        // than the window would otherwise make this a scan of the whole buffer every
        // frame. Past that bound the boundary splits the line, and the tail is rescanned
        // while the head stays cached — wrong only for a match spanning more than a
        // screen, which is not a thing a find bar is used to look for.
        let mut back = 0u64;
        while back < rows
            && start > range.start
            && self.absolute_line(start - 1).is_some_and(|line| line.wrapped())
        {
            start -= 1;
            back += 1;
        }
        start
    }

    fn alternate(&self) -> bool {
        self.is_alternate_screen()
    }

    fn read_line(&self, line: u64, out: &mut Vec<char>) -> Option<bool> {
        let line = self.absolute_line(line)?;
        line.write_chars(0, mt_core::GridSource::cols(self), out);
        Some(line.wrapped())
    }
}

/// The production counterpart to the `Term` impl above: the renderer feeds a search its
/// `Session` directly, never the model inside it.
///
/// Hand-kept identical to `impl LineSource for Term` above, method for method — a fix to
/// one (`live_start`'s walk-back, especially) belongs in both.
impl LineSource for mt_core::Session {
    fn cols(&self) -> u16 {
        mt_core::GridSource::cols(self)
    }

    fn lines(&self) -> Range<u64> {
        self.line_range()
    }

    fn live_start(&self) -> u64 {
        let range = self.line_range();
        let rows = u64::from(mt_core::GridSource::rows(self));
        let mut start = range.end.saturating_sub(rows).max(range.start);
        // Bounded by a screenful: the walk is `O(1)` a step, but a logical line longer
        // than the window would otherwise make this a scan of the whole buffer every
        // frame. Past that bound the boundary splits the line, and the tail is rescanned
        // while the head stays cached — wrong only for a match spanning more than a
        // screen, which is not a thing a find bar is used to look for.
        let mut back = 0u64;
        while back < rows
            && start > range.start
            && self.absolute_line(start - 1).is_some_and(|line| line.wrapped())
        {
            start -= 1;
            back += 1;
        }
        start
    }

    fn alternate(&self) -> bool {
        self.is_alternate_screen()
    }

    fn read_line(&self, line: u64, out: &mut Vec<char>) -> Option<bool> {
        let line = self.absolute_line(line)?;
        line.write_chars(0, mt_core::GridSource::cols(self), out);
        Some(line.wrapped())
    }
}

/// A whole-buffer search, run a slice at a time.
///
/// Two halves, and the split is the whole design:
///
/// * **History** — every line below [`LineSource::live_start`] — cannot change once it is
///   there, so it is swept a bounded number of lines per frame and the result is kept.
/// * **The tail** — the live screen, plus the history line its first row continues — is
///   rewritten by every prompt redraw, so it is rescanned outright. It is `rows` lines,
///   which is the same screenful the viewport-only search used to scan every rebuild.
///
/// What survives underneath it is absolute line numbers: output arriving pushes lines from
/// the tail into history, where the sweep picks them up when it reaches them, and history
/// falling off the far end takes its matches with it. A rewrap is the one thing that
/// cannot be followed — it renumbers every line *and* moves every wrap boundary — so a
/// column change starts the cached half over.
pub struct Scan {
    pattern: Pattern,
    options: SearchOptions,
    /// The layout the cached half was swept at. A change here throws it away.
    cols: u16,
    alternate: bool,
    /// The oldest line still in the buffer, and the first line of the mutable tail.
    oldest: u64,
    live_start: u64,
    /// How far the sweep has reached.
    at: u64,
    capped: bool,
    live_capped: bool,
    /// A line the matcher could not finish inside its backtracking budget. The count is a
    /// floor from then on, so the panel keeps saying it is still counting rather than
    /// presenting a number that skipped work.
    gave_up: bool,
    history: Vec<Match>,
    live: Vec<Match>,
    /// One logical line's characters, reused: a sweep must not allocate per line.
    chars: Vec<char>,
}

impl Scan {
    #[must_use]
    pub fn new(query: &str, options: SearchOptions) -> Self {
        Self {
            pattern: Pattern::compile(query, options),
            options,
            // Nothing has been swept at any width yet, so the first `sync` starts the
            // sweep rather than continuing one.
            cols: 0,
            alternate: false,
            oldest: 0,
            live_start: u64::MAX,
            at: 0,
            capped: false,
            live_capped: false,
            gave_up: false,
            history: Vec::new(),
            live: Vec::new(),
            chars: Vec::new(),
        }
    }

    /// Every match found so far, oldest line first.
    pub fn iter(&self) -> impl Iterator<Item = &Match> {
        self.history.iter().chain(self.live.iter())
    }

    #[must_use]
    pub fn total(&self) -> usize {
        self.history.len() + self.live.len()
    }

    /// Whether the count can be trusted as a total rather than as a floor — false while
    /// the sweep is still running, and false once either half has hit its cap.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.at >= self.live_start && !self.capped && !self.live_capped && !self.gave_up
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<Match> {
        self.history
            .get(index)
            .or_else(|| self.live.get(index - self.history.len()))
            .copied()
    }

    /// Where a remembered match now sits in the set, or `None` if it is no longer in it.
    #[must_use]
    pub fn index_of(&self, key: (u64, u16)) -> Option<usize> {
        if let Ok(index) = self.history.binary_search_by_key(&key, |m| m.key()) {
            return Some(index);
        }
        self.live
            .binary_search_by_key(&key, |m| m.key())
            .ok()
            .map(|index| index + self.history.len())
    }

    /// The first match at or after `line` — how a fresh query picks a hit near what the
    /// user is looking at instead of the oldest one in the buffer.
    #[must_use]
    pub fn first_at_or_after(&self, line: u64) -> Option<usize> {
        let index = self.history.partition_point(|m| m.line < line);
        if index < self.history.len() {
            return Some(index);
        }
        let index = self.live.partition_point(|m| m.line < line);
        (index < self.live.len()).then(|| self.history.len() + index)
    }

    /// Reconciles the cached half with a buffer that has moved under it.
    fn sync(&mut self, src: &dyn LineSource) {
        let range = src.lines();
        let (cols, alternate) = (src.cols(), src.alternate());
        if cols != self.cols || alternate != self.alternate {
            self.cols = cols;
            self.alternate = alternate;
            self.history.clear();
            self.at = range.start;
        }
        if range.start > self.oldest {
            // History fell off the far end: those lines are gone, not merely off screen.
            self.history.retain(|m| m.line >= range.start);
            self.at = self.at.max(range.start);
        }
        self.oldest = range.start;
        let live_start = src.live_start().max(range.start);
        if live_start < self.live_start {
            // The tail grew backwards over lines the sweep had already cached — a wrap
            // now runs into the live screen. Give them back, or they are counted twice.
            self.history.retain(|m| m.line < live_start);
            self.at = self.at.min(live_start);
        }
        self.live_start = live_start;
        // Derived, never latched: every branch above can hand room back, and a sweep that
        // stayed parked because the set was once full would never look at the lines it had
        // skipped — the count would then shrink towards nothing as history rolled past it.
        self.capped = self.history.len() >= HISTORY_CAP;
    }

    /// Sweeps up to `budget` display lines of history, resuming where it left off.
    ///
    /// Returns the span of lines that produced new matches, so a caller can tell whether
    /// anything it is drawing has changed — during a scan the view is normally at the live
    /// bottom, where nothing the sweep finds needs geometry at all.
    pub fn sweep(&mut self, src: &dyn LineSource, budget: usize) -> Option<Range<u64>> {
        self.sync(src);
        if matches!(self.pattern, Pattern::Empty) || self.cols == 0 {
            self.at = self.live_start;
            return None;
        }
        let cols = self.cols;
        let mut chars = std::mem::take(&mut self.chars);
        let mut read = 0usize;
        let mut found: Option<Range<u64>> = None;
        while read < budget && self.at < self.live_start && !self.capped {
            let start = self.at;
            chars.clear();
            let end = read_logical(src, start, self.live_start, &mut chars, &mut read);
            self.at = end.max(start + 1);
            if chars.is_empty() {
                continue;
            }
            let before = self.history.len();
            let (pattern, options, hits) = (&self.pattern, self.options, &mut self.history);
            let whole = scan_line(pattern, options, &chars, |at, to| {
                hits.push(place(start, cols, at, to));
                hits.len() < HISTORY_CAP
            });
            // A line that spent the matcher's budget is a floor, not an answer: the count
            // must not settle on it.
            self.gave_up |= !whole;
            self.capped = self.history.len() >= HISTORY_CAP;
            if self.history.len() > before {
                found = Some(found.map_or(start..end, |span| span.start..end));
            }
        }
        self.chars = chars;
        found
    }

    /// Rescans the mutable tail. Bounded by the live screen's height.
    pub fn refresh_live(&mut self, src: &dyn LineSource) {
        self.sync(src);
        self.live.clear();
        self.live_capped = false;
        if matches!(self.pattern, Pattern::Empty) || self.cols == 0 {
            return;
        }
        let (cols, stop) = (self.cols, src.lines().end);
        let mut chars = std::mem::take(&mut self.chars);
        let mut at = self.live_start;
        let mut read = 0usize;
        while at < stop && !self.live_capped {
            let start = at;
            chars.clear();
            let end = read_logical(src, start, stop, &mut chars, &mut read);
            at = end.max(start + 1);
            if chars.is_empty() {
                continue;
            }
            let (pattern, options, hits) = (&self.pattern, self.options, &mut self.live);
            let whole = scan_line(pattern, options, &chars, |a, to| {
                hits.push(place(start, cols, a, to));
                hits.len() < LIVE_CAP
            });
            self.gave_up |= !whole;
            self.live_capped = self.live.len() >= LIVE_CAP;
        }
        self.chars = chars;
    }
}

/// Appends one **logical** line — every display line a wrap runs across — and returns the
/// line after it. A query straddling the wrap point is invisible otherwise, and the text
/// past it would be searched from the wrong column.
fn read_logical(
    src: &dyn LineSource,
    start: u64,
    stop: u64,
    out: &mut Vec<char>,
    read: &mut usize,
) -> u64 {
    let mut line = start;
    loop {
        let Some(wrapped) = src.read_line(line, out) else {
            return line;
        };
        *read += 1;
        line += 1;
        if !wrapped || line >= stop {
            return line;
        }
    }
}

/// A character offset into a joined logical line, back as an absolute position. Every
/// display line contributed exactly `cols` characters, which is what makes this exact.
fn place(start: u64, cols: u16, at: usize, end: usize) -> Match {
    let cols = usize::from(cols);
    Match {
        line: start + (at / cols) as u64,
        col: (at % cols) as u16,
        len: (end - at) as u32,
    }
}

#[cfg(test)]
mod backtracking_budget {
    use super::*;

    /// `a*a*a*a*b` over a row of `a`s is the classic backtracker bomb, and this matcher had
    /// no defence: measured in release on one 80-column line, two adjacent quantifiers cost
    /// 0.9 ms, three 25 ms, four 331 ms and five 4.79 s — roughly 14x each, over as many as
    /// 50 000 lines, on the thread that also services input. A nine-character find query
    /// froze every window with no way to cancel, quit, or even redraw.
    ///
    /// The budget turns that into a bounded miss. This asserts the bound in *steps* rather
    /// than in wall-clock, so it means the same thing on a loaded machine as on an idle one.
    #[test]
    fn a_pathological_pattern_gives_up_instead_of_hanging() {
        let line: Vec<char> = std::iter::repeat_n('a', 80).collect();
        let options = SearchOptions { case: false, regex: true, word: false };
        let pattern = Pattern::compile("a*a*a*a*a*b", options);

        let start = std::time::Instant::now();
        let mut hits = 0usize;
        let whole = scan_line(&pattern, options, &line, |_, _| {
            hits += 1;
            true
        });
        let took = start.elapsed();

        assert!(!whole, "the line should have been reported as unfinished");
        assert_eq!(hits, 0, "there is no `b` on the line to find");
        // Generous by two orders of magnitude against the 4.79 s this took unbudgeted: the
        // point is that it is bounded, not that it is fast on this particular machine.
        assert!(took.as_millis() < 500, "budgeted match still took {took:?}");
    }

    /// The budget must not cost ordinary queries their answers.
    #[test]
    fn an_everyday_pattern_still_finishes_and_still_matches() {
        let line: Vec<char> = "error: cannot open /etc/hosts (code 13)".chars().collect();
        let options = SearchOptions { case: false, regex: true, word: false };
        for query in ["error", "c[ao]nnot", "code \\d+", "^error", "hosts.*13"] {
            let pattern = Pattern::compile(query, options);
            let mut hits = 0usize;
            let whole = scan_line(&pattern, options, &line, |_, _| {
                hits += 1;
                true
            });
            assert!(whole, "{query} did not finish inside the budget");
            assert!(hits > 0, "{query} found nothing");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLS: u16 = 40;

    /// A buffer shaped the way the model holds one: display lines from an absolute
    /// number, each saying whether it wraps, and a tail standing in for the live screen.
    struct Buffer {
        first: u64,
        width: u16,
        lines: Vec<(String, bool)>,
        /// How many lines at the end are the mutable tail.
        live: usize,
        alternate: bool,
    }

    impl Buffer {
        fn new(lines: &[&str], live: usize) -> Self {
            Self {
                // Not zero: a scan that confused an absolute line with a viewport row
                // would still pass every assertion below if the two started together.
                first: 1_000,
                width: COLS,
                lines: lines.iter().map(|s| ((*s).to_string(), false)).collect(),
                live,
                alternate: false,
            }
        }

        /// Marks `line` as wrapping into the next, which joins the two into one logical
        /// line for the matcher.
        fn wrap(mut self, line: usize) -> Self {
            self.lines[line].1 = true;
            self
        }

        /// Output arriving: a line joins the buffer and the tail slides forward.
        fn push(&mut self, text: &str) {
            self.lines.push((text.to_string(), false));
        }

        /// History falling off the far end.
        fn trim(&mut self, lines: usize) {
            self.lines.drain(..lines);
            self.first += lines as u64;
        }
    }

    impl LineSource for Buffer {
        fn cols(&self) -> u16 {
            self.width
        }

        fn lines(&self) -> Range<u64> {
            self.first..self.first + self.lines.len() as u64
        }

        fn live_start(&self) -> u64 {
            let mut start = self.lines.len() - self.live;
            while start > 0 && self.lines[start - 1].1 {
                start -= 1;
            }
            self.first + start as u64
        }

        fn alternate(&self) -> bool {
            self.alternate
        }

        fn read_line(&self, line: u64, out: &mut Vec<char>) -> Option<bool> {
            let (text, wrapped) = self.lines.get(line.checked_sub(self.first)? as usize)?;
            out.extend(
                text.chars()
                    .chain(std::iter::repeat(' '))
                    .take(usize::from(self.width)),
            );
            Some(*wrapped)
        }
    }

    /// One sweep with no budget worth speaking of, then the tail — the answer a
    /// single-pass search would give.
    fn scan(src: &Buffer, query: &str, options: SearchOptions) -> Vec<Match> {
        let mut scan = Scan::new(query, options);
        scan.sweep(src, usize::MAX);
        scan.refresh_live(src);
        assert!(scan.is_complete(), "one unbounded sweep did not finish");
        scan.iter().copied().collect()
    }

    /// The columns a query was found at, which is what most of these assert.
    fn cols(found: &[Match]) -> Vec<u16> {
        found.iter().map(|m| m.col).collect()
    }

    fn hits(lines: &[&str], query: &str, options: SearchOptions) -> Vec<(u16, u16, u16)> {
        let src = Buffer::new(lines, 1);
        scan(&src, query, options)
            .iter()
            .map(|m| ((m.line - src.first) as u16, m.col, m.len as u16))
            .collect()
    }

    /// The default is what this build has always done: case-insensitive literal.
    #[test]
    fn a_literal_query_is_case_insensitive_until_the_switch_is_on() {
        let lines = ["Texel and texel", ""];
        assert_eq!(hits(&lines, "texel", SearchOptions::default()).len(), 2);
        let cased = SearchOptions { case: true, ..SearchOptions::default() };
        let found = hits(&lines, "texel", cased);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, 10, "the cased match was not the lower-case one");
    }

    /// `word`: the span must not touch a word character on either side.
    #[test]
    fn the_word_switch_rejects_a_match_inside_a_longer_word() {
        let lines = ["texel texelSize subtexel", ""];
        let plain = hits(&lines, "texel", SearchOptions::default());
        assert_eq!(plain.len(), 3, "expected all three substrings without the switch");

        let worded = SearchOptions { word: true, ..SearchOptions::default() };
        let found = hits(&lines, "texel", worded);
        assert_eq!(found.len(), 1, "only the standalone word should survive");
        assert_eq!(found[0].1, 0);
    }

    /// The regex subset, over the cases a find bar actually gets typed into it.
    #[test]
    fn the_regex_switch_supports_the_subset_it_claims() {
        let rx = SearchOptions { regex: true, ..SearchOptions::default() };
        // `.` and `+`
        assert_eq!(hits(&["ab abc abcc", ""], "abc+", rx).len(), 2);
        // character class with a range
        assert_eq!(hits(&["a1 b2 cc", ""], "[a-z][0-9]", rx).len(), 2);
        // negated class
        assert_eq!(hits(&["ax ay az", ""], "a[^y]", rx).len(), 2);
        // escapes
        assert_eq!(hits(&["x1 y2 zz", ""], r"\w\d", rx).len(), 2);
        // `?` is optional, `*` is greedy
        assert_eq!(hits(&["color colour", ""], "colou?r", rx).len(), 2);
        // anchors bind to the row
        assert_eq!(hits(&["abc", "xabc"], "^abc", rx).len(), 1);

        // Case folding still applies to a pattern unless the switch is on.
        assert_eq!(hits(&["ABC", ""], "abc", rx).len(), 1);
        let cased = SearchOptions { regex: true, case: true, ..SearchOptions::default() };
        assert_eq!(hits(&["ABC", ""], "abc", cased).len(), 0);
    }

    /// A half-typed pattern is a normal state of a live find bar. It must fall back to a
    /// literal rather than blanking the results on every keystroke through `[`.
    #[test]
    fn a_malformed_pattern_falls_back_to_a_literal() {
        let rx = SearchOptions { regex: true, ..SearchOptions::default() };
        assert_eq!(Pattern::compile("[a-", rx), Pattern::Literal("[a-".chars().collect()));
        assert_eq!(Pattern::compile("*ab", rx), Pattern::Literal("*ab".chars().collect()));
        // And it still finds the literal text on screen.
        assert_eq!(hits(&["a [a- b", ""], "[a-", rx).len(), 1);
    }

    /// A pattern that can match nothing must not spin: `a*` matches zero characters
    /// everywhere, and a matcher that did not advance would never finish the row.
    #[test]
    fn a_zero_width_match_cannot_loop() {
        let rx = SearchOptions { regex: true, ..SearchOptions::default() };
        let found = hits(&["bbb", ""], "a*", rx);
        assert!(found.is_empty(), "a zero-width match was reported as a hit");
        // And one that can match something still does.
        assert_eq!(hits(&["baab", ""], "a*", rx).len(), 1);
    }

    /// An empty query matches nothing, not everything.
    #[test]
    fn an_empty_query_finds_nothing() {
        assert_eq!(Pattern::compile("", SearchOptions::default()), Pattern::Empty);
        assert!(hits(&["anything", ""], "", SearchOptions::default()).is_empty());
    }

    /// The switches compose: regex plus word plus case is one query, not three.
    #[test]
    fn the_three_switches_compose() {
        let all = SearchOptions { case: true, regex: true, word: true };
        let lines = ["Texel texel texelSize", ""];
        let found = hits(&lines, "[a-z]+el", all);
        assert_eq!(found.len(), 1, "expected only the lower-case standalone word");
        assert_eq!(found[0].1, 6);
    }

    // ---- the incremental driver ---------------------------------------------

    /// A history of `n` lines with the needle at `at`, and a screenful of live rows.
    fn deep(n: usize, at: usize, needle: &str) -> Buffer {
        let mut lines: Vec<String> = (0..n).map(|i| format!("line {i}")).collect();
        lines[at] = format!("here is the {needle} you wanted");
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        Buffer::new(&refs, 24)
    }

    /// The whole point: the thing you are looking for scrolled past long ago.
    #[test]
    fn a_match_far_above_the_viewport_is_found() {
        let src = deep(5_000, 3, "texel");
        let found = scan(&src, "texel", SearchOptions::default());
        assert_eq!(found.len(), 1, "the buffer search never reached history");
        assert_eq!(found[0].line, src.first + 3);
        assert_eq!(found[0].col, 12);
        assert_eq!(found[0].len, 5);
    }

    /// And the live screen is still searched, from the same numbering.
    #[test]
    fn a_match_on_the_live_screen_is_found() {
        let src = deep(5_000, 4_990, "texel");
        let found = scan(&src, "texel", SearchOptions::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, src.first + 4_990);
        assert!(
            found[0].line >= src.live_start(),
            "the fixture put the match in history, not on the live screen"
        );
    }

    /// A logical line the model wrapped across two display rows is **one** line to the
    /// matcher: a query straddling the wrap point is found, once, and the text after it
    /// is not searched a second time on its own.
    #[test]
    fn a_wrapped_line_is_counted_once() {
        // 40 columns: the needle starts at column 38 and runs onto the next row.
        let head = format!("{}te", " ".repeat(38));
        let src = Buffer::new(&[&head, "xel and texel again", "tail"], 1).wrap(0);
        let found = scan(&src, "texel", SearchOptions::default());
        assert_eq!(found.len(), 2, "the straddling match was lost or doubled");

        let across = found[0];
        assert_eq!(across.line, src.first, "the run is anchored on the row it starts on");
        assert_eq!(across.col, 38);
        assert_eq!(across.len, 5, "the run did not carry across the wrap");

        // The continuation row is not a logical line of its own, so the second hit is
        // reported against it exactly once rather than once per pass over it.
        assert_eq!(found[1].line, src.first + 1);
        assert_eq!(found[1].col, 8);
    }

    /// The resume path. A scan interrupted a line at a time gives the same set as one
    /// run in a single pass — the counter is allowed to be behind, never wrong.
    #[test]
    fn an_interrupted_scan_gives_the_same_set_as_one_pass() {
        let mut src = deep(400, 7, "texel");
        src.lines[120].0 = "another texel here".to_string();
        src.lines[398].0 = "a live texel".to_string();
        let once = scan(&src, "texel", SearchOptions::default());

        let mut scan = Scan::new("texel", SearchOptions::default());
        let mut passes = 0;
        while !scan.is_complete() {
            scan.sweep(&src, 3);
            scan.refresh_live(&src);
            passes += 1;
            assert!(passes < 1_000, "the sweep never finished");
        }
        assert!(passes > 1, "the fixture finished in one pass and tested nothing");
        assert_eq!(scan.iter().copied().collect::<Vec<_>>(), once);
    }

    /// Until it finishes, the count is a floor and says so.
    #[test]
    fn a_scan_in_flight_does_not_claim_a_total() {
        let src = deep(400, 7, "texel");
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, 10);
        assert!(!scan.is_complete(), "ten lines of four hundred claimed a total");
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert!(scan.is_complete());
    }

    /// Output arriving under a live query pushes lines out of the tail and into history.
    /// Absolute numbering is what makes that survivable: nothing is counted twice, and
    /// what has scrolled past is still found.
    #[test]
    fn output_arriving_during_a_scan_is_neither_lost_nor_doubled() {
        let mut src = Buffer::new(&["texel one", "nothing", "texel two"], 2);
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert_eq!(scan.total(), 2);

        // Three more lines arrive: the tail slides forward and `texel two` becomes
        // history without being re-counted.
        for text in ["texel three", "quiet", "quiet"] {
            src.push(text);
        }
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        let lines: Vec<u64> = scan.iter().map(|m| m.line).collect();
        assert_eq!(lines, vec![src.first, src.first + 2, src.first + 3]);
    }

    /// History that has fallen off the far end takes its matches with it, rather than
    /// leaving the counter claiming hits on text the buffer no longer holds.
    #[test]
    fn trimmed_history_takes_its_matches_with_it() {
        let mut src = Buffer::new(&["texel one", "quiet", "texel two", "quiet"], 2);
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert_eq!(scan.total(), 2);

        src.trim(2);
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert_eq!(scan.total(), 1);
        assert_eq!(scan.get(0).map(|m| m.line), Some(src.first));
    }

    /// A trim that frees room under the cap has to let the sweep move again.
    ///
    /// `capped` latched, the pointer stayed parked where the set filled up: history then
    /// rolled past it and the count shrank towards nothing while un-swept lines sat
    /// ahead of it — a search that quietly stopped searching.
    #[test]
    fn a_trim_that_frees_room_under_the_cap_restarts_the_sweep() {
        let lines: Vec<String> = (0..HISTORY_CAP + 400).map(|_| "texel".to_string()).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut src = Buffer::new(&refs, 1);
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert!(!scan.is_complete(), "the fixture never reached the cap");
        // A line the sweep stopped short of. Absolute, so a trim does not renumber it.
        let unreached = src.first + HISTORY_CAP as u64 + 300;
        assert!(scan.index_of((unreached, 0)).is_none(), "the cap did not stop the sweep");

        // Half the cached half falls off the far end, which is room for the lines the
        // sweep never reached.
        src.trim(HISTORY_CAP / 2);
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert!(
            scan.index_of((unreached, 0)).is_some(),
            "the sweep stayed parked after the trim freed room under the cap"
        );
        assert!(scan.is_complete(), "the sweep did not finish once it could");
    }

    /// A rewrap renumbers every line and moves every wrap boundary, so the cached half
    /// cannot be carried across one — it starts over, and says it is counting again.
    #[test]
    fn a_column_change_starts_the_cached_half_over() {
        let mut src = deep(400, 7, "texel");
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert!(scan.is_complete());

        src.width = 60;
        scan.sweep(&src, 1);
        assert!(!scan.is_complete(), "a rewrap left the old sweep standing");
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert_eq!(scan.total(), 1);
    }

    /// The alternate screen numbers its rows in the parked primary's space. A cached
    /// history match would alias straight onto them, so the transition restarts too.
    #[test]
    fn the_alternate_screen_starts_the_cached_half_over() {
        let mut src = deep(400, 7, "texel");
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert_eq!(scan.total(), 1);

        src.alternate = true;
        scan.sweep(&src, 1);
        assert!(!scan.is_complete());
    }

    /// A query with no hits is a finished scan with nothing in it, not an unfinished one.
    #[test]
    fn a_query_with_no_matches_still_finishes() {
        let src = deep(200, 7, "texel");
        let mut scan = Scan::new("nowhere", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert!(scan.is_complete());
        assert_eq!(scan.total(), 0);
        assert_eq!(scan.first_at_or_after(0), None);
    }

    /// The cap is a hard stop, and a capped count is a floor — the panel must not present
    /// it as a total.
    #[test]
    fn the_match_list_is_capped_and_admits_it() {
        let lines: Vec<String> = (0..HISTORY_CAP + 50).map(|_| "texel".to_string()).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let src = Buffer::new(&refs, 1);
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert_eq!(scan.total(), HISTORY_CAP + 1, "history overran its cap");
        assert!(!scan.is_complete(), "a capped count was presented as a total");
    }

    /// A fresh query picks the hit nearest what the user is looking at. Index 0 over a
    /// whole buffer is the oldest match in fifty thousand lines, which would throw the
    /// view to the top of history on every keystroke.
    #[test]
    fn the_first_hit_at_or_after_a_line_is_the_one_a_fresh_query_takes() {
        let mut src = Buffer::new(&["texel", "quiet", "texel", "quiet", "texel"], 2);
        src.lines[3].0 = "quiet".to_string();
        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&src, usize::MAX);
        scan.refresh_live(&src);
        assert_eq!(cols(&scan.iter().copied().collect::<Vec<_>>()), vec![0, 0, 0]);

        assert_eq!(scan.first_at_or_after(src.first), Some(0));
        assert_eq!(scan.first_at_or_after(src.first + 1), Some(1));
        assert_eq!(scan.first_at_or_after(src.first + 3), Some(2));
        assert_eq!(scan.first_at_or_after(src.first + 5), None);

        // And a walked-to match is remembered by where it is, not by its index.
        assert_eq!(scan.index_of((src.first + 2, 0)), Some(1));
        assert_eq!(scan.index_of((src.first + 1, 0)), None);
    }

    /// The `Term` impl is the one that ships. It has to agree with the model about which
    /// absolute line a match is on, across history and the live screen alike.
    #[test]
    fn a_real_term_reports_the_lines_the_model_does() {
        let mut term = mt_core::Term::new(40, 6);
        for i in 0..60 {
            let line = if i == 4 {
                "a texel in history\r\n".to_string()
            } else if i == 58 {
                "a texel on screen\r\n".to_string()
            } else {
                format!("line {i}\r\n")
            };
            term.advance(line.as_bytes(), 1_000);
        }

        let mut scan = Scan::new("texel", SearchOptions::default());
        scan.sweep(&term, usize::MAX);
        scan.refresh_live(&term);
        assert!(scan.is_complete());
        let found: Vec<Match> = scan.iter().copied().collect();
        assert_eq!(found.len(), 2, "history and the live screen were not both searched");

        let first = term.line_range().start;
        assert_eq!(found[0].line, first + 4);
        assert_eq!(found[1].line, first + 58);
        assert_eq!(cols(&found), vec![2, 2]);
        // The second one is on screen; `viewport_row` is the model's own answer for that.
        assert!(term.viewport_row(found[1].line).is_some());
        assert!(term.viewport_row(found[0].line).is_none());
    }
}

