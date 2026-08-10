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

use mt_core::GridSource;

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

/// One row of the grid, as characters. The matcher works on this rather than on the grid
/// directly so the regex walker can look either side of a match for `word`.
fn read_row(source: &dyn GridSource, row: u16, cols: u16, out: &mut Vec<char>) {
    out.clear();
    out.extend((0..cols).map(|col| source.cell(col, row).map_or(' ', |cell| cell.ch)));
}

/// Matches `nodes` against `line[at..]`, returning the end index of the match.
///
/// Backtracking, because the subset has no alternation: a greedy repeat that overshoots
/// only has to give characters back one at a time. Bounded by the row width, so the worst
/// case is quadratic in a single line rather than exponential.
fn walk(nodes: &[Node], line: &[char], at: usize, case: bool) -> Option<usize> {
    let Some((first, rest)) = nodes.split_first() else {
        return Some(at);
    };
    match first {
        Node::Start => (at == 0).then(|| walk(rest, line, at, case)).flatten(),
        Node::End => (at == line.len()).then(|| walk(rest, line, at, case)).flatten(),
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
                if let Some(done) = walk(rest, line, end, case) {
                    return Some(done);
                }
                if taken == 0 {
                    break;
                }
                taken -= 1;
                end -= 1;
            }
            None
        }
        node => (at < line.len() && matches_one(node, line[at], case))
            .then(|| walk(rest, line, at + 1, case))
            .flatten(),
    }
}

/// `word`: the span must not touch a word character on either side.
fn word_bounded(line: &[char], start: usize, end: usize) -> bool {
    let before = start == 0 || !is_word(line[start - 1]);
    let after = end >= line.len() || !is_word(line[end]);
    before && after
}

/// Finds every match on the visible grid, as `(row, col, len)`.
///
/// Capped: one query over a wide screen can produce thousands of hits, and the highlight
/// geometry is per match.
pub fn find(
    source: &dyn GridSource,
    pattern: &Pattern,
    options: SearchOptions,
    cols: u16,
    rows: u16,
    cap: usize,
    out: &mut Vec<(u16, u16, u16)>,
    line: &mut Vec<char>,
) {
    out.clear();
    if matches!(pattern, Pattern::Empty) || cols == 0 {
        return;
    }
    for row in 0..rows {
        read_row(source, row, cols, line);
        let mut col = 0usize;
        while col < line.len() {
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
                Pattern::Regex(nodes) => walk(nodes, line, col, options.case),
            };
            match end {
                // A zero-width match (`a*` against nothing) would loop forever here.
                Some(end) if end > col => {
                    if !options.word || word_bounded(line, col, end) {
                        out.push((row, col as u16, (end - col) as u16));
                        if out.len() >= cap {
                            return;
                        }
                        col = end;
                        continue;
                    }
                    col += 1;
                }
                _ => col += 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::StaticGrid;

    const COLS: u16 = 40;

    fn grid(lines: &[&str]) -> StaticGrid {
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        StaticGrid::new(&owned, COLS, lines.len() as u16, 0xffff_ffff)
    }

    fn hits(lines: &[&str], query: &str, options: SearchOptions) -> Vec<(u16, u16, u16)> {
        let g = grid(lines);
        let pattern = Pattern::compile(query, options);
        let mut out = Vec::new();
        let mut line = Vec::new();
        find(&g, &pattern, options, COLS, lines.len() as u16, 999, &mut out, &mut line);
        out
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
}
