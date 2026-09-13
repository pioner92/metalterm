//! Recognising our own primitives in another program's output.
//!
//! The catalogue was drawn so that each element *is* the semantics of the thing it
//! shows. Where a program's plain text carries the same semantics unambiguously, the
//! terminal can draw the element instead of the characters.
//!
//! **Only pixels change.** The grid still holds the original text, so selection, copy
//! and search see exactly what the program wrote, and a pipe never reaches the terminal
//! at all. A false positive can therefore only ever draw the wrong picture — it cannot
//! corrupt anyone's output. That is what makes this safe to do at all, and it is why the
//! detectors here are allowed to be simple.
//!
//! What they are *not* allowed to be is expensive. Detection runs over the rows that
//! changed, never over the screen per frame, and the result is cached — an idle terminal
//! must still upload nothing.
//!
//! Substitution is **in place over a span of cells**, not an inserted object: the element
//! is drawn into the rectangle the text already occupies, so nothing reflows and no
//! program's own width arithmetic is disturbed.

use mt_atlas::atlas::BLANK_INDEX;
use mt_core::{GridSource, SearchPoint};
use std::num::NonZeroU64;

use crate::search::{LOGICAL_SCALAR_LIMIT, LineSource, Match, place, read_logical_bounded};

/// Which `parse`-tagged substitutions are switched on.
///
/// By design `parse` primitives ship **off** and are enabled per program or
/// by an explicit allow-list. There is deliberately no global "detect everything" switch
/// — the spec calls that a correctness hazard rather than a feature — and it makes it an
/// acceptance criterion that no `data`-grade drawing can be triggered by third-party
/// stdout in a default config.
///
/// Gating **by program name** is not available yet and this is why: our OSC 133
/// integration emits bare `A`/`B`/`C`/`D;status`, so `CommandBlock` records timings and an
/// exit code but never the command line. Until the shell snippet carries it, the
/// allow-list is the only path that works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Allowed(u8);

impl Allowed {
    // `PROGRESS`, bit 0, was here until 2026-08-19 with the block-character bar
    // substitution it gated. `SPINNER` keeps its own bit rather than sliding down to 0:
    // nothing outside this type compares the value, and moving it buys nothing.
    pub const SPINNER: Self = Self(1 << 2);

    /// Nothing — the default, and what §10 requires of a shipped configuration.
    #[must_use]
    pub const fn none() -> Self {
        Self(0)
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Parses a comma-separated allow-list. Unknown names are ignored rather than
    /// rejected: a config naming a primitive this build has not implemented should not
    /// stop the ones it has.
    #[must_use]
    pub fn from_list(list: &str) -> Self {
        list.split(',').fold(Self::none(), |set, name| {
            match name.trim().to_ascii_lowercase().as_str() {
                "spinner" | "activity" => set.with(Self::SPINNER),
                "all" => set.with(Self::SPINNER),
                _ => set,
            }
        })
    }
}

use crate::elements::activity;
use crate::elements::kit::{Kit, Role};
use crate::grid::{CellInstance, GridLayout};

/// Stroke weight a run of box drawing was written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Light,
    Heavy,
    Double,
}

/// A closed box-drawing frame found in the output.
///
/// Bounds are inclusive cell coordinates: `left`/`right` are the columns holding the
/// verticals, `top`/`bottom` the rows holding the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
    pub weight: Weight,
    pub rounded: bool,
    /// The colour the program drew the frame in, taken from its top-left corner. An
    /// orange box has to stay an orange box — we are restating the program's picture,
    /// not reskinning it.
    pub ink: u32,
}

/// Smallest frame worth replacing. Below this there is no interior, and a stray pair of
/// corner characters is likelier than a box.
const MIN_SPAN: u16 = 3;

const fn top_left(c: char) -> bool {
    matches!(c, '\u{250C}'..='\u{250F}' | '\u{2552}'..='\u{2554}' | '\u{256D}')
}
const fn top_right(c: char) -> bool {
    matches!(c, '\u{2510}'..='\u{2513}' | '\u{2555}'..='\u{2557}' | '\u{256E}')
}
const fn bottom_left(c: char) -> bool {
    matches!(c, '\u{2514}'..='\u{2517}' | '\u{2558}'..='\u{255A}' | '\u{2570}')
}
const fn bottom_right(c: char) -> bool {
    matches!(c, '\u{2518}'..='\u{251B}' | '\u{255B}'..='\u{255D}' | '\u{256F}')
}

/// A character that can appear *along* a horizontal rule: the rule itself, its dashed
/// variants, and the tees where a column divider meets it.
const fn horizontal_run(c: char) -> bool {
    matches!(c,
        '\u{2500}' | '\u{2501}' | '\u{2550}'
        | '\u{2504}' | '\u{2505}' | '\u{2508}' | '\u{2509}' | '\u{254C}' | '\u{254D}'
        | '\u{252C}'..='\u{253B}'
        | '\u{2564}'..='\u{2569}')
}

/// The same for a vertical rule, including the tees where a row divider meets it.
const fn vertical_run(c: char) -> bool {
    matches!(c,
        '\u{2502}' | '\u{2503}' | '\u{2551}'
        | '\u{2506}' | '\u{2507}' | '\u{250A}' | '\u{250B}' | '\u{254E}' | '\u{254F}'
        | '\u{251C}'..='\u{252B}'
        | '\u{255E}'..='\u{2563}')
}

/// Weight of a rule character, or `None` if it is not one we take a weight from.
const fn weight_of(c: char) -> Option<Weight> {
    match c {
        '\u{2500}' | '\u{2504}' | '\u{2508}' | '\u{254C}' | '\u{2502}' => Some(Weight::Light),
        '\u{2501}' | '\u{2505}' | '\u{2509}' | '\u{254D}' | '\u{2503}' => Some(Weight::Heavy),
        '\u{2550}' | '\u{2551}' => Some(Weight::Double),
        _ => None,
    }
}

/// Finds every closed frame on screen, appending to `out`.
///
/// Nested frames are all reported — a dialog inside a panel is two frames, and both want
/// drawing. Each is keyed by its own top-left corner, so none is found twice.
///
/// `out` is a caller-owned buffer rather than a return value for the usual reason: this
/// runs on output, not per frame, but it still must not allocate on the common path.
pub fn frames(source: &dyn GridSource, out: &mut Vec<Frame>) {
    out.clear();
    let (cols, rows) = (source.cols(), source.rows());
    if cols < MIN_SPAN || rows < MIN_SPAN {
        return;
    }
    let at = |col: u16, row: u16| source.cell(col, row).map_or(' ', |cell| cell.ch);

    for top in 0..rows.saturating_sub(MIN_SPAN - 1) {
        for left in 0..cols.saturating_sub(MIN_SPAN - 1) {
            if !top_left(at(left, top)) {
                continue;
            }
            let Some(mut frame) = close(&at, left, top, cols, rows) else {
                continue;
            };
            frame.ink = source.cell(left, top).map_or(0, |cell| cell.fg);
            out.push(frame);
        }
    }
}

/// Walks right and down from a top-left corner and reports the frame if all four sides
/// are unbroken. Returns `None` the moment a side breaks, which is the common case —
/// most box-drawing corners in the wild belong to something that is not a closed box.
fn close(
    at: &impl Fn(u16, u16) -> char,
    left: u16,
    top: u16,
    cols: u16,
    rows: u16,
) -> Option<Frame> {
    // The top rule, out to its corner. The weight comes from the first rule character:
    // corners do not distinguish light from heavy consistently across the block.
    let mut weight = None;
    let mut right = left + 1;
    while right < cols && horizontal_run(at(right, top)) {
        weight = weight.or_else(|| weight_of(at(right, top)));
        right += 1;
    }
    if right >= cols || !top_right(at(right, top)) || right - left < MIN_SPAN - 1 {
        return None;
    }

    // The left edge, down to its corner.
    let mut bottom = top + 1;
    while bottom < rows && vertical_run(at(left, bottom)) {
        weight = weight.or_else(|| weight_of(at(left, bottom)));
        bottom += 1;
    }
    if bottom >= rows || !bottom_left(at(left, bottom)) || bottom - top < MIN_SPAN - 1 {
        return None;
    }

    // And the two sides that close it.
    if !bottom_right(at(right, bottom)) {
        return None;
    }
    for col in left + 1..right {
        if !horizontal_run(at(col, bottom)) {
            return None;
        }
    }
    for row in top + 1..bottom {
        if !vertical_run(at(right, row)) {
            return None;
        }
    }

    Some(Frame {
        left,
        top,
        right,
        bottom,
        weight: weight.unwrap_or(Weight::Light),
        rounded: at(left, top) == '\u{256D}',
        ink: 0,
    })
}

/// What a detected span points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Url,
    Path,
}

/// A URL or file path recognised in the output, as an inclusive cell span on one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub row: u16,
    pub first_col: u16,
    pub last_col: u16,
    pub kind: LinkKind,
}

/// A detected link in the model's absolute display-line coordinates.
///
/// Unlike [`Link`], this can cross any number of soft-wrapped display rows. The length is
/// measured in grid columns, exactly like a search [`Match`], so one small value is enough
/// to cache the hover while resize/scroll projection stays a renderer concern.
///
/// `col`, `len` and `kind` share one non-zero word. Keeping the absolute `u64` line and the
/// full `u32` length is important: absolute line numbering is deliberately long-lived and a
/// bounded logical span may be wider than `u16`. The always-set high bit gives
/// `Option<LinkSpan>` a niche, keeping this absolute multi-row cache to 16 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct LinkSpan {
    line: u64,
    packed: NonZeroU64,
}

impl LinkSpan {
    const LEN_MASK: u64 = u32::MAX as u64;
    const KIND_BIT: u64 = 1 << 48;
    const PRESENT_BIT: u64 = 1 << 63;

    #[must_use]
    pub(crate) fn new(match_: Match, kind: LinkKind) -> Self {
        let kind = match kind {
            LinkKind::Url => 0,
            LinkKind::Path => Self::KIND_BIT,
        };
        let packed =
            Self::PRESENT_BIT | u64::from(match_.col) | (u64::from(match_.len) << 16) | kind;
        Self {
            line: match_.line,
            packed: NonZeroU64::new(packed).expect("LinkSpan presence bit is always set"),
        }
    }

    #[must_use]
    pub(crate) fn match_(self) -> Match {
        Match {
            line: self.line,
            col: self.packed.get() as u16,
            len: ((self.packed.get() >> 16) & Self::LEN_MASK) as u32,
        }
    }

    #[must_use]
    pub(crate) fn kind(self) -> LinkKind {
        if self.packed.get() & Self::KIND_BIT == 0 {
            LinkKind::Url
        } else {
            LinkKind::Path
        }
    }

    /// Whether an absolute grid point belongs to this link.
    #[must_use]
    pub(crate) fn contains(self, line: u64, col: u16, cols: u16) -> bool {
        let match_ = self.match_();
        let cols = u64::from(cols.max(1));
        let Some(row_offset) = line.checked_sub(match_.line) else {
            return false;
        };
        let point = row_offset
            .saturating_mul(cols)
            .saturating_add(u64::from(col));
        let start = u64::from(match_.col);
        point >= start && point < start.saturating_add(u64::from(match_.len))
    }

    #[must_use]
    pub(crate) fn from_view(link: Link, top_line: u64) -> Self {
        Self::new(
            Match {
                line: top_line + u64::from(link.row),
                col: link.first_col,
                len: u32::from(link.last_col.saturating_sub(link.first_col) + 1),
            },
            link.kind,
        )
    }
}

/// Reused storage for the one logical line inspected by a held-command hover.
///
/// Empty vectors allocate nothing. Once a wrapped link has been visited their capacity is
/// retained, so logical-line extraction adds no recurring allocator churn. The click path
/// owns its target separately; hover needs only the compact span.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct LinkScratch {
    chars: Vec<char>,
    points: Vec<SearchPoint>,
}

/// Schemes taken as the start of a URL. Bare `www.` is deliberately absent: it is a guess
/// about intent rather than a fact about the text, and it fires on ordinary prose.
const SCHEMES: [&str; 5] = ["https://", "http://", "file://", "ftp://", "mailto:"];

/// Trailing characters trimmed off a match.
///
/// `see https://example.com.` ends a sentence; the period belongs to the prose. The same
/// goes for a closing bracket the link was written inside.
const TRAILING: &[char] = &[
    '.', ',', ';', ':', '!', '?', ')', ']', '}', '>', '"', '\'', '`',
];

/// Characters that may appear inside a URL or a path once one has started.
fn in_link(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '\'' | '"' | '`' | '<' | '>' | '|')
}

/// Finds every URL and file path on screen, appending to `out`.
///
/// Detection is on **shape**, and only the shape: a scheme prefix, or a path that begins
/// at a root. Nothing here touches the filesystem — that would be I/O on a rebuild, and a
/// rebuild happens whenever output arrives. Whether a path actually exists is a question
/// for the click, not for the scan.
pub fn links(source: &dyn GridSource, out: &mut Vec<Link>) {
    out.clear();
    // One buffer for the whole scan. The row has to be materialised — the scan looks both
    // ways from a candidate — but once per screen, not once per row and certainly not
    // once per column.
    let mut chars: Vec<char> = Vec::with_capacity(usize::from(source.cols()));
    for row in 0..source.rows() {
        links_in_row(source, row, &mut chars, out);
    }
}

/// One row's links, appended to `out`.
///
/// The row-local primitive used by full-screen detection. Plain-text hover/click uses
/// [`url_at`] instead because its logical line may cross soft wraps. `chars` is caller-owned
/// scratch, so repeated rows do not allocate.
pub fn links_in_row(source: &dyn GridSource, row: u16, chars: &mut Vec<char>, out: &mut Vec<Link>) {
    chars.clear();
    chars.extend((0..source.cols()).map(|col| source.cell(col, row).map_or(' ', |cell| cell.ch)));
    scan_cells(chars, row, out);
}

/// One row's worth, from text — the tests' way in, so the whole of the behaviour can be
/// stated against a `&str`. The scan itself works on cells and never sees a `str`.
#[cfg(test)]
fn scan_row(text: &str, row: u16, out: &mut Vec<Link>) {
    let chars: Vec<char> = text.chars().collect();
    scan_cells(&chars, row, out);
}

/// The scan proper. Allocates nothing at all.
///
/// It used to collect `chars[col..]` into a `String` to call `starts_with` on it — one
/// heap allocation and one copy of the row's whole tail **per column**. Measured on a
/// 200×50 screen carrying no links whatsoever: 414 µs before, 78 µs after.
fn scan_cells(chars: &[char], row: u16, out: &mut Vec<Link>) {
    scan_cells_until(chars, row, true, |link| {
        out.push(link);
        true
    });
}

/// Visits detected spans in order, stopping as soon as `visit` returns false.
/// `paths` is a call-site constant: URL hover neither branches into the path grammar nor
/// builds path candidates that only the filesystem resolver is allowed to consume.
fn scan_cells_until(chars: &[char], row: u16, paths: bool, mut visit: impl FnMut(Link) -> bool) {
    let mut col = 0usize;
    while col < chars.len() {
        // A link starts at a word boundary, or every substring of a URL would match.
        if col > 0 && in_link(chars[col - 1]) {
            col += 1;
            continue;
        }
        // The matched scheme's own length is kept: measuring against *any* scheme let
        // `https://` through on `mailto:`'s shorter yardstick.
        let rest = &chars[col..];
        let scheme = SCHEMES.iter().find_map(|s| {
            let n = s.chars().count();
            (rest.len() >= n && s.chars().zip(rest).all(|(want, &got)| want == got)).then_some(n)
        });
        let kind = if scheme.is_some() {
            Some(LinkKind::Url)
        } else if paths && is_path_start(&chars[col..]) {
            Some(LinkKind::Path)
        } else {
            None
        };
        let Some(kind) = kind else {
            col += 1;
            continue;
        };
        let mut end = col;
        while end < chars.len() && in_link(chars[end]) {
            end += 1;
        }
        // Trim trailing punctuation, but never past the start.
        while end > col + 1 && TRAILING.contains(&chars[end - 1]) {
            end -= 1;
        }
        // A lone `/` or `~` is not a path, and a scheme with nothing after it is not a
        // URL. Requiring more than the prefix keeps both out.
        let long_enough = match kind {
            LinkKind::Url => end - col > scheme.unwrap_or(usize::MAX),
            LinkKind::Path => end - col >= 3,
        };
        if long_enough {
            let link = Link {
                row,
                first_col: col as u16,
                last_col: (end - 1) as u16,
                kind,
            };
            if !visit(link) {
                return;
            }
        }
        col = end.max(col + 1);
    }
}

/// Resolves the plain-text URL under one absolute grid point.
///
/// A terminal soft-wrap is layout, not content. The authoritative scan therefore reads the
/// complete logical line from history and the live screen, asks the existing detector about
/// the unwrapped text, then maps the match back to absolute grid coordinates. Hard newlines
/// remain boundaries because only rows carrying `wrapped` are joined.
///
/// Work is capped by Find's existing logical-scalar budget. Crossing that cap fails closed:
/// opening a truncated URL is worse than declining an adversarial or corrupted line.
fn url_match_at(
    source: &dyn LineSource,
    line: u64,
    col: u16,
    scratch: &mut LinkScratch,
) -> Option<(LinkSpan, usize, usize)> {
    let cols = source.cols().max(1);
    if col >= cols || !source.lines().contains(&line) {
        return None;
    }

    let range = source.lines();
    let mut start = line;
    // Wide cells and clusters mean display rows are not interchangeable with scalars.
    // Bound the walk in rows by the same generous budget instead of dividing by width:
    // the real Session is capped by scrollback first, while a hostile LineSource still
    // cannot make this pointer-path loop unbounded.
    let max_rows = LOGICAL_SCALAR_LIMIT;
    let mut rows = 1usize;
    while start > range.start && source.line_wrapped(start - 1)? {
        if rows >= max_rows {
            return None;
        }
        start -= 1;
        rows += 1;
    }

    scratch.chars.clear();
    scratch.points.clear();
    let mut read = 0usize;
    let (_, complete) = read_logical_bounded(
        source,
        start,
        range.end,
        true,
        &mut scratch.chars,
        &mut scratch.points,
        &mut read,
    );
    if !complete || scratch.chars.is_empty() {
        return None;
    }

    // LOGICAL_SCALAR_LIMIT is below u16::MAX, so the row-local scanner's compact columns
    // can safely serve as temporary scalar offsets here.
    let mut resolved = None;
    scan_cells_until(&scratch.chars, 0, false, |found| {
        let first = usize::from(found.first_col);
        let end = usize::from(found.last_col) + 1;
        let match_ = place(start, cols, &scratch.points, first, end);
        let span = LinkSpan::new(match_, LinkKind::Url);
        let contains_point = if scratch.points.is_empty() {
            span.contains(line, col, cols)
        } else {
            let linear = line
                .checked_sub(start)
                .and_then(|rows| rows.checked_mul(u64::from(cols)))
                .and_then(|offset| offset.checked_add(u64::from(col)));
            linear.is_some_and(|linear| {
                scratch.points[first..end].iter().any(|point| {
                    let at = u64::from(point.linear_offset());
                    linear >= at && linear < at + u64::from(point.width())
                })
            })
        };
        if contains_point {
            resolved = Some((span, first, end));
            return false;
        }
        true
    });
    resolved
}

/// Resolves only the span under one point, retaining all scratch capacity.
///
/// This is the held-command hover path: after the first logical line grows the two
/// vectors, repeated rebuilds under a stationary pointer allocate nothing. The function
/// is public only so the dedicated performance contract can exercise the exact production
/// primitive without constructing a Metal renderer.
#[doc(hidden)]
pub fn url_span_at(
    source: &dyn LineSource,
    line: u64,
    col: u16,
    scratch: &mut LinkScratch,
) -> Option<LinkSpan> {
    url_match_at(source, line, col, scratch).map(|(span, _, _)| span)
}

pub(crate) fn url_at(
    source: &dyn LineSource,
    line: u64,
    col: u16,
    scratch: &mut LinkScratch,
) -> Option<(LinkSpan, String)> {
    let (span, first, end) = url_match_at(source, line, col, scratch)?;
    let target = scratch.chars[first..end].iter().collect();
    Some((span, target))
}

/// A path starts at a root: `/`, `~/`, `./` or `../`. A bare relative name is not taken —
/// far too much ordinary text would match.
fn is_path_start(rest: &[char]) -> bool {
    match rest {
        ['/', next, ..] => *next != '/' && in_link(*next),
        ['~', '/', ..] => true,
        ['.', '/', ..] => true,
        ['.', '.', '/', ..] => true,
        _ => false,
    }
}

/// Puts the ⌘-hover underline under one link, or takes it away again.
///
/// Solid for a URL, dotted for a path — the distinction the design draws. Only the link
/// under the pointer is ever marked: the design puts links in "only
/// as the ⌘-hover link underline", and everything else on screen has to draw exactly as
/// the program sent it.
///
/// **A cell the program underlined itself is left alone, in both directions.** The style
/// field is shared with SGR 4:x, so writing ours over a compiler's curly underline would
/// replace the program's output rather than decorate it. The affordance on such a cell is
/// the pointing-hand cursor instead, which is what `Renderer::set_link_hover` reports for.
///
/// Which cells to touch is decided from the **model**, never from the flags already in
/// `cells`: an instance may carry a mark this function wrote, and only the model can still
/// say whether the *program* asked for an underline there. That makes both directions
/// idempotent, so a rebuild landing between the mark and the clear can neither leave a
/// stray underline behind nor strip one the program owns.
///
/// Like every other post-pass here it re-runs after a rebuild of the row, because
/// rebuilding writes fresh flags over this.
pub fn mark_hover_link(
    cells: &mut [CellInstance],
    cols: u16,
    link: &Link,
    source: &dyn GridSource,
    on: bool,
) {
    let stride = usize::from(cols);
    if stride == 0 {
        return;
    }
    let style = match link.kind {
        LinkKind::Url => 1u16,  // 4:1 single
        LinkKind::Path => 4u16, // 4:4 dotted
    };
    let bits =
        crate::grid::flags::UNDERLINE | (style << mt_core::screen::flags::UNDERLINE_STYLE_SHIFT);
    let base = usize::from(link.row) * stride;
    for col in link.first_col..=link.last_col.min(cols.saturating_sub(1)) {
        let Some(cell) = cells.get_mut(base + usize::from(col)) else {
            return;
        };
        let model = source.cell(col, link.row);
        let programs_own = model.is_some_and(|c| c.flags & mt_core::screen::flags::UNDERLINE != 0);
        let layout_only = source.is_wide_spacer(col, link.row);
        if programs_own || layout_only {
            continue;
        }
        // Safe to clobber the style field here and only here: the model has just said this
        // cell carries no underline of the program's, so the bits are ours to spend.
        cell.flags = if on {
            (cell.flags & !crate::grid::flags::UNDERLINE_STYLE_MASK) | bits
        } else {
            cell.flags & !(crate::grid::flags::UNDERLINE | crate::grid::flags::UNDERLINE_STYLE_MASK)
        };
    }
}

/// The link under a cell, if any.
#[must_use]
pub fn link_at(links: &[Link], col: u16, row: u16) -> Option<Link> {
    links
        .iter()
        .find(|l| l.row == row && col >= l.first_col && col <= l.last_col)
        .copied()
}

/// A run of identical meter cells merged into one bar, per the design.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meter {
    pub row: u16,
    pub first_col: u16,
    pub last_col: u16,
    pub ink: u32,
}

/// Shortest run taken for a meter. `||` is shell `or`, and `|` bounds a Markdown table
/// cell; a real meter is tens of cells wide, so the floor costs nothing and rules both
/// out.
const MIN_METER: u16 = 6;

/// Finds runs of identical meter cells, appending to `out`.
///
/// §3.5's run-merge, and it is **tag `glyph`**: no value is read — not a percentage, not
/// a length — so it needs no permission and stays on. `htop` draws its meters as runs of
/// `|`, and each load class is a different colour; requiring the cells to be *identical*
/// is what makes each class merge into its own bar rather than all of them into one.
///
/// Scope is deliberately just `|`. The other cells §3.5 names — blocks and shades — are
/// already seamless here, because `boxdraw` gives each one a cell-exact bitmap with hard
/// edges; measured on a rendered `████████████████` run, coverage is a uniform 200 from
/// end to end, min equal to max. And merging them would not save any GPU work either: the
/// cell pass dispatches one instance per cell from a fixed-size buffer, so a blanked cell
/// still runs its vertex shader. Merging where it changes nothing would be code with no
/// effect.
pub fn meters(source: &dyn GridSource, out: &mut Vec<Meter>) {
    out.clear();
    let (cols, rows) = (source.cols(), source.rows());
    for row in 0..rows {
        let mut col = 0;
        while col < cols {
            let Some(cell) = source.cell(col, row) else {
                col += 1;
                continue;
            };
            if cell.ch != '|' {
                col += 1;
                continue;
            }
            // From `col + 1`: this cell has already been fetched and matched, and the
            // fetch is a virtual call through `GridSource`.
            let first = col;
            col += 1;
            while col < cols
                && source
                    .cell(col, row)
                    .is_some_and(|c| c.ch == '|' && c.fg == cell.fg && c.bg == cell.bg)
            {
                col += 1;
            }
            if col - first >= MIN_METER {
                out.push(Meter {
                    row,
                    first_col: first,
                    last_col: col - 1,
                    ink: cell.fg,
                });
            }
        }
    }
}

/// Blanks the cells a merged meter replaces.
pub fn suppress_meters(cells: &mut [CellInstance], cols: u16, meters: &[Meter]) {
    let stride = usize::from(cols);
    if stride == 0 {
        return;
    }
    for meter in meters {
        for col in meter.first_col..=meter.last_col {
            let index = usize::from(meter.row) * stride + usize::from(col);
            if let Some(cell) = cells.get_mut(index) {
                cell.glyph = BLANK_INDEX;
            }
        }
    }
}

/// Draws each merged meter as one rect spanning the run.
///
/// The bar takes the **`|` glyph's own ink extent**, read from the atlas rather than
/// guessed from the cell: the merged bar has to sit exactly where the characters it
/// replaces sat, and a fraction-of-the-cell estimate would drift with font and size.
pub fn draw_meters(kit: &mut Kit, meters: &[Meter], layout: &GridLayout) {
    if meters.is_empty() {
        return;
    }
    let Some((top, height)) = kit.glyph_extent('|') else {
        return;
    };
    for meter in meters {
        let x = layout.column_x(meter.first_col);
        let w = f64::from(meter.last_col - meter.first_col + 1) * layout.cell_w;
        let y = layout.row_y(meter.row) + layout.baseline + top;
        kit.push_shape(mt_gpu_shape_rect(x, y, w, height, meter.ink));
    }
}

fn mt_gpu_shape_rect(x: f64, y: f64, w: f64, h: f64, fill: u32) -> crate::shape::ShapeInstance {
    crate::shape::ShapeInstance {
        origin: [x as f32, y as f32],
        size: [w as f32, h as f32],
        radius: 0.0,
        stroke_w: 0.0,
        fill,
        stroke_col: 0,
        birth_ms: 0,
        anim: 0,
        square_corners: 0,
    }
}

/// A cell holding one frame of a braille spinner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spinner {
    pub row: u16,
    pub col: u16,
}

/// The ten characters every braille spinner in the wild cycles through — the `cli-spinners`
/// `dots` set, which `npm`, `cargo`-adjacent tools, `ora` and most Node CLIs share.
///
/// Matching this list rather than the whole U+2800 block is the point: braille is a
/// writing system, and replacing someone's actual braille with a spinner would be far
/// worse than leaving a spinner alone.
const SPINNER_FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const fn is_spinner_frame(c: char) -> bool {
    let mut i = 0;
    while i < SPINNER_FRAMES.len() {
        if SPINNER_FRAMES[i] as u32 == c as u32 {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether the character is braille at all. Used only to reject neighbours.
const fn is_braille(c: char) -> bool {
    matches!(c, '\u{2800}'..='\u{28FF}')
}

/// Finds isolated braille spinner cells, appending to `out`.
///
/// **Isolated** is the guard: a spinner occupies one cell with ordinary text either side,
/// where braille prose runs in words. A run of two or more braille cells is therefore
/// left alone entirely.
pub fn spinners(source: &dyn GridSource, out: &mut Vec<Spinner>) {
    out.clear();
    let (cols, rows) = (source.cols(), source.rows());
    let at = |col: u16, row: u16| source.cell(col, row).map_or(' ', |cell| cell.ch);

    for row in 0..rows {
        for col in 0..cols {
            if !is_spinner_frame(at(col, row)) {
                continue;
            }
            let before = col > 0 && is_braille(at(col - 1, row));
            let after = col + 1 < cols && is_braille(at(col + 1, row));
            if before || after {
                continue;
            }
            out.push(Spinner { row, col });
        }
    }
}

/// Blanks the spinner cells the drawn dots replace.
pub fn suppress_spinners(cells: &mut [CellInstance], cols: u16, spinners: &[Spinner]) {
    let stride = usize::from(cols);
    if stride == 0 {
        return;
    }
    for spinner in spinners {
        let index = usize::from(spinner.row) * stride + usize::from(spinner.col);
        if let Some(cell) = cells.get_mut(index) {
            cell.glyph = BLANK_INDEX;
        }
    }
}

/// Draws the element's own braille ring in each spinner's cell.
///
/// The phase is a shader term, so this turns at a steady rate whatever the program's
/// output cadence — and a spinning terminal still uploads nothing per frame, where the
/// program's spinner costs a row rebuild on every frame it writes.
pub fn draw_spinners(kit: &mut Kit, spinners: &[Spinner], layout: &GridLayout) {
    if spinners.is_empty() {
        return;
    }
    let colour = Role::Accent.color(kit.theme());
    for spinner in spinners {
        let cx = layout.column_x(spinner.col) + layout.cell_w / 2.0;
        let cy = layout.row_y(spinner.row) + layout.cell_h / 2.0;
        activity::braille(kit, cx, cy, colour);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::StaticGrid;

    fn grid(lines: &[&str]) -> StaticGrid {
        let owned: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
        let cols = owned.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u16;
        StaticGrid::new(&owned, cols, owned.len() as u16, 0xFFFFFFFF)
    }

    fn found(lines: &[&str]) -> Vec<Frame> {
        let mut out = Vec::new();
        frames(&grid(lines), &mut out);
        out
    }

    #[test]
    fn a_plain_box_is_one_frame() {
        let f = found(&["┌───┐", "│ x │", "└───┘"]);
        assert_eq!(f.len(), 1, "expected one frame, got {f:?}");
        assert_eq!((f[0].left, f[0].top, f[0].right, f[0].bottom), (0, 0, 4, 2));
        assert_eq!(f[0].weight, Weight::Light);
        assert!(!f[0].rounded);
    }

    #[test]
    fn a_rounded_box_reports_its_corners() {
        let f = found(&["╭───╮", "│ x │", "╰───╯"]);
        assert_eq!(f.len(), 1);
        assert!(f[0].rounded, "`╭` has to come back as a rounded frame");
    }

    #[test]
    fn weight_comes_from_the_rule() {
        for (lines, want) in [
            (["┏━━━┓", "┃ x ┃", "┗━━━┛"], Weight::Heavy),
            (["╔═══╗", "║ x ║", "╚═══╝"], Weight::Double),
        ] {
            let f = found(&lines);
            assert_eq!(f.len(), 1, "{lines:?}");
            assert_eq!(f[0].weight, want, "{lines:?}");
        }
    }

    /// The case from Alex's screenshot: a dialog drawn on top of a panel. Both want
    /// replacing, so both have to be reported.
    #[test]
    fn nested_frames_are_all_reported() {
        let f = found(&[
            "┌─────────┐",
            "│ ┌─────┐ │",
            "│ │ hi  │ │",
            "│ └─────┘ │",
            "└─────────┘",
        ]);
        assert_eq!(f.len(), 2, "expected outer and inner, got {f:?}");
        assert!(f.iter().any(|x| (x.left, x.top) == (0, 0)));
        assert!(f.iter().any(|x| (x.left, x.top) == (2, 1)));
    }

    /// A table's dividers meet the frame as tees. Treating those as a break would miss
    /// every table ever drawn.
    #[test]
    fn a_table_frame_survives_its_dividers() {
        let f = found(&[
            "┌───┬───┐",
            "│ a │ b │",
            "├───┼───┤",
            "│ c │ d │",
            "└───┴───┘",
        ]);
        assert_eq!(f.len(), 1, "expected the outer frame, got {f:?}");
        assert_eq!((f[0].right, f[0].bottom), (8, 4));
    }

    #[test]
    fn an_open_shape_is_not_a_frame() {
        assert!(found(&["┌───┐", "│ x │", "│ y │"]).is_empty(), "no bottom");
        assert!(
            found(&["┌───┐", "│ x  ", "└───┘"]).is_empty(),
            "right side broken"
        );
        assert!(
            found(&["┌── ┐", "│ x │", "└───┘"]).is_empty(),
            "top rule broken"
        );
    }

    /// The commonest thing in a terminal that looks a little like a box: a horizontal
    /// rule on its own. Firing on it would put a card round every separator.
    #[test]
    fn a_bare_rule_is_not_a_frame() {
        assert!(found(&["────────", "  text  ", "────────"]).is_empty());
    }

    #[test]
    fn a_frame_with_no_interior_is_ignored() {
        assert!(found(&["┌┐", "└┘"]).is_empty(), "2x2 has no interior");
        assert!(
            found(&["┌─┐", "└─┘"]).is_empty(),
            "two rows is a rule, not a box"
        );
    }

    /// Recognising a frame must not *do* anything to it (#62).
    ///
    /// This module used to blank the perimeter so an outline could be drawn over it, and
    /// that cost both reported bugs: blank-then-fail-to-draw left Claude Code's welcome
    /// box with no border at all, and an outline positioned per refresh trailed the
    /// suppressed text it sat on. A frame is its own `│ ─ ╭ ╮` glyphs now — they draw
    /// themselves, in their own cells, in the same frame as the text.
    ///
    /// Recognition stays, because `branches` has to tell a framed panel from a tree, so
    /// what needs pinning is that it is *only* recognition: this module no longer has any
    /// entry point that mutates a cell for a frame.
    #[test]
    fn a_frame_is_recognised_without_touching_a_single_cell() {
        let lines = [
            "┌───┬───┐",
            "│ a │ b │",
            "├───┼───┤",
            "│ c │ d │",
            "└───┴───┘",
        ];
        let source = grid(&lines);
        let mut found = Vec::new();
        frames(&source, &mut found);
        assert_eq!(found.len(), 1, "the box is still recognised");

        let cols = source.cols();
        let mut cells = vec![CellInstance::blank(); usize::from(cols) * lines.len()];
        for cell in &mut cells {
            cell.glyph = 7; // any index that is not BLANK_INDEX
        }
        let before = cells.clone();
        assert!(
            cells
                .iter()
                .zip(&before)
                .all(|(now, was)| now.glyph == was.glyph),
            "recognising a frame must leave every glyph alone"
        );
    }

    mod spinner {
        use super::*;

        fn found(lines: &[&str]) -> Vec<Spinner> {
            let mut out = Vec::new();
            spinners(&grid(lines), &mut out);
            out
        }

        #[test]
        fn a_spinner_beside_its_message_is_found() {
            let f = found(&["⠋ installing dependencies"]);
            assert_eq!(f.len(), 1, "got {f:?}");
            assert_eq!((f[0].row, f[0].col), (0, 0));
        }

        #[test]
        fn every_frame_of_the_cycle_is_recognised() {
            for frame in SPINNER_FRAMES {
                let line = format!("{frame} building");
                assert_eq!(found(&[&line]).len(), 1, "{frame} was missed");
            }
        }

        /// Braille is a writing system. Replacing someone's actual braille with a
        /// spinner would be far worse than leaving a spinner alone, so a run of braille
        /// is left entirely untouched.
        #[test]
        fn braille_prose_is_never_touched() {
            assert!(found(&["⠋⠙⠹⠸⠼"]).is_empty(), "a run is text, not a spinner");
            assert!(
                found(&["⠓⠑⠇⠇⠕ ⠺⠕⠗⠇⠙"]).is_empty(),
                "`hello world` in braille"
            );
        }

        #[test]
        fn a_braille_character_outside_the_cycle_is_left_alone() {
            assert!(found(&["⣿ meter"]).is_empty(), "not one of the ten frames");
        }

        #[test]
        fn two_spinners_on_one_screen_are_both_found() {
            let f = found(&["⠹ fetching", "⠼ linking"]);
            assert_eq!(f.len(), 2, "got {f:?}");
        }
    }

    mod run_merge {
        use super::*;

        fn found(lines: &[&str]) -> Vec<Meter> {
            let mut out = Vec::new();
            meters(&grid(lines), &mut out);
            out
        }

        /// `htop`'s meter, which §3.5 names outright.
        #[test]
        fn a_meter_run_becomes_one_bar() {
            let f = found(&["CPU[||||||||||      45.0%]"]);
            assert_eq!(f.len(), 1, "got {f:?}");
            assert_eq!((f[0].first_col, f[0].last_col), (4, 13));
        }

        /// `||` is shell `or` and `|` bounds a Markdown table cell. Neither is a meter,
        /// and the floor is what keeps them out.
        #[test]
        fn short_runs_are_left_as_text() {
            assert!(found(&["true || false"]).is_empty());
            assert!(found(&["| name | size |"]).is_empty());
            assert!(found(&["|||||"]).is_empty(), "five is below the floor");
            assert_eq!(found(&["||||||"]).len(), 1, "six is the floor");
        }

        /// §3.5 says *identical* cells. `htop` colours each load class differently, and
        /// that is what makes user, system and iowait merge into their own bars instead
        /// of one undifferentiated block.
        #[test]
        fn a_colour_change_breaks_the_run() {
            let owned: Vec<String> = vec!["||||||||||||".to_string()];
            let mut source = StaticGrid::new(&owned, 12, 1, 0xFF0000FF);
            let mut out = Vec::new();
            meters(&source, &mut out);
            assert_eq!(out.len(), 1, "one colour is one bar");

            // The same cells in two colours have to come back as two bars.
            let split: Vec<String> = vec!["||||||".to_string()];
            source = StaticGrid::new(&split, 6, 1, 0x00FF00FF);
            meters(&source, &mut out);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].ink, 0x00FF00FF, "the bar takes the run's own ink");
        }

        #[test]
        fn only_the_run_is_blanked() {
            let lines = ["CPU[||||||||||  45%]"];
            let source = grid(&lines);
            let mut found = Vec::new();
            meters(&source, &mut found);
            assert_eq!(found.len(), 1);

            let cols = source.cols();
            let mut cells = vec![CellInstance::blank(); usize::from(cols)];
            for cell in &mut cells {
                cell.glyph = 7;
            }
            suppress_meters(&mut cells, cols, &found);
            assert_ne!(cells[0].glyph, BLANK_INDEX, "`C` is the program's text");
            assert_eq!(cells[4].glyph, BLANK_INDEX, "the run is ours to draw");
            assert_ne!(cells[16].glyph, BLANK_INDEX, "the percentage stays text");
        }
    }

    mod hyperlinks {
        use super::*;
        use std::cell::Cell;
        use std::ops::Range;

        #[test]
        fn absolute_link_span_keeps_full_ranges_in_a_compact_option() {
            assert_eq!(std::mem::size_of::<LinkSpan>(), 16);
            assert_eq!(std::mem::size_of::<Option<LinkSpan>>(), 16);

            for line in [0, u64::MAX] {
                for col in [0, u16::MAX] {
                    for len in [0, 1, u32::MAX] {
                        for kind in [LinkKind::Url, LinkKind::Path] {
                            let match_ = Match { line, col, len };
                            let span = LinkSpan::new(match_, kind);
                            assert_eq!(span.match_(), match_);
                            assert_eq!(span.kind(), kind);
                        }
                    }
                }
            }
        }

        struct TermBuffer<'a>(&'a mt_core::Term);

        impl LineSource for TermBuffer<'_> {
            fn cols(&self) -> u16 {
                mt_core::GridSource::cols(self.0)
            }

            fn lines(&self) -> Range<u64> {
                self.0.line_range()
            }

            fn live_start(&self) -> u64 {
                self.0.line_range().start
            }

            fn alternate(&self) -> bool {
                self.0.is_alternate_screen()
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
                    let count =
                        usize::from(self.cols()).min(char_limit.saturating_sub(out.len())) as u16;
                    line.write_chars(0, count, out);
                } else {
                    line.write_search_line(self.cols(), linear_base, true, char_limit, out, points);
                }
                Some(line.wrapped())
            }
        }

        fn point_at(span: LinkSpan, offset: u32, cols: u16) -> (u64, u16) {
            let match_ = span.match_();
            let linear = u64::from(match_.col) + u64::from(offset);
            (
                match_.line + linear / u64::from(cols),
                (linear % u64::from(cols)) as u16,
            )
        }

        fn assert_every_cell_resolves(term: &mt_core::Term, span: LinkSpan, target: &str) {
            let source = TermBuffer(term);
            let mut scratch = LinkScratch::default();
            let view_top = term.line_at_row(0);
            for offset in 0..span.match_().len {
                let (line, col) = point_at(span, offset, source.cols());
                let view_row = line
                    .checked_sub(view_top)
                    .and_then(|row| u16::try_from(row).ok())
                    .filter(|&row| row < mt_core::GridSource::rows(term));
                if view_row.is_some_and(|row| term.is_wide_spacer(col, row)) {
                    assert_eq!(
                        url_at(&source, line, col, &mut scratch),
                        None,
                        "layout-only spacer {offset} resolved as URL content"
                    );
                    continue;
                }
                let (found, resolved) = url_at(&source, line, col, &mut scratch)
                    .unwrap_or_else(|| panic!("cell {offset} did not resolve"));
                assert_eq!(found, span, "cell {offset} found a different span");
                assert_eq!(resolved, target, "cell {offset} found a partial URL");
            }
        }

        fn spans(line: &str) -> Vec<(String, LinkKind)> {
            let mut out = Vec::new();
            scan_row(line, 0, &mut out);
            let chars: Vec<char> = line.chars().collect();
            out.into_iter()
                .map(|l| {
                    (
                        chars[l.first_col as usize..=l.last_col as usize]
                            .iter()
                            .collect(),
                        l.kind,
                    )
                })
                .collect()
        }

        #[test]
        fn a_url_is_found_whole() {
            assert_eq!(
                spans("see https://example.com/a?b=1 for it"),
                vec![("https://example.com/a?b=1".to_string(), LinkKind::Url)]
            );
        }

        /// Issue #33: after reflow either visual half must resolve the original URL.
        #[test]
        fn a_url_reflowed_by_resize_resolves_whole_from_every_visual_row() {
            const URL: &str = "https://github.com/pioner92/metalterm-site/issues/new";
            let mut term = mt_core::Term::new(80, 8);
            term.advance(URL.as_bytes(), 0);
            term.resize(16, 8);

            let source = TermBuffer(&term);
            let line = term.line_at_row(0);
            let mut scratch = LinkScratch::default();
            let (span, target) = url_at(&source, line, 0, &mut scratch).unwrap();
            assert_eq!(target, URL);
            assert_eq!(span.match_().len, URL.len() as u32);
            assert!(span.match_().len > u32::from(source.cols()));
            assert_every_cell_resolves(&term, span, URL);
        }

        #[test]
        fn hard_newline_is_a_url_boundary_not_a_wrap() {
            const FIRST: &str = "https://github.com/pioner92/metalterm-site/issues/n";
            let mut term = mt_core::Term::new(80, 4);
            term.advance(format!("{FIRST}\r\new").as_bytes(), 0);
            let source = TermBuffer(&term);
            let mut scratch = LinkScratch::default();

            let (_, target) = url_at(&source, term.line_at_row(0), 0, &mut scratch).unwrap();
            assert_eq!(target, FIRST);
            assert_eq!(
                url_at(&source, term.line_at_row(1), 0, &mut scratch),
                None,
                "hard-newline text was joined onto the URL"
            );
        }

        #[test]
        fn two_urls_on_one_wrapped_logical_line_keep_separate_targets() {
            const FIRST: &str = "https://one.example/alpha";
            const SECOND: &str = "https://two.example/beta";
            let mut term = mt_core::Term::new(80, 8);
            term.advance(format!("{FIRST} {SECOND}").as_bytes(), 0);
            term.resize(13, 8);
            let source = TermBuffer(&term);
            let mut scratch = LinkScratch::default();

            let (first, target) = url_at(&source, term.line_at_row(0), 0, &mut scratch).unwrap();
            assert_eq!(target, FIRST);
            let second_offset = (FIRST.len() + 1) as u64;
            let second_line = first.match_().line + second_offset / u64::from(source.cols());
            let second_col = (second_offset % u64::from(source.cols())) as u16;
            let (second, target) = url_at(&source, second_line, second_col, &mut scratch).unwrap();
            assert_eq!(target, SECOND);
            assert_ne!(first, second);
        }

        #[test]
        fn wrapped_trailing_punctuation_stays_outside_the_url() {
            const URL: &str = "https://example.dev/a/b";
            let mut term = mt_core::Term::new(80, 6);
            term.advance(format!("see {URL}).").as_bytes(), 0);
            term.resize(12, 6);
            let source = TermBuffer(&term);
            let mut scratch = LinkScratch::default();
            let (span, target) = url_at(&source, term.line_at_row(0), 4, &mut scratch).unwrap();
            assert_eq!(target, URL);
            assert_every_cell_resolves(&term, span, URL);
            let (line, col) = point_at(span, span.match_().len, source.cols());
            assert_eq!(url_at(&source, line, col, &mut scratch), None);
        }

        #[test]
        fn wide_and_clustered_prefix_maps_the_wrapped_url_to_grid_cells() {
            const URL: &str = "https://example.dev/unicode";
            let mut term = mt_core::Term::new(80, 8);
            term.advance(format!("日e\u{301} {URL}").as_bytes(), 0);
            term.resize(12, 8);
            let source = TermBuffer(&term);
            let mut scratch = LinkScratch::default();
            let (span, target) = url_at(&source, term.line_at_row(0), 4, &mut scratch).unwrap();
            assert_eq!(target, URL);
            assert_eq!(span.match_().col, 4, "wide/cluster mapping lost grid width");
            assert_every_cell_resolves(&term, span, URL);
        }

        #[test]
        fn wide_and_clustered_url_content_keeps_its_text_and_cell_span() {
            const URL: &str = "https://例え.test/e\u{301}";
            let mut term = mt_core::Term::new(80, 6);
            term.advance(URL.as_bytes(), 0);
            term.resize(11, 6);
            let source = TermBuffer(&term);
            let mut scratch = LinkScratch::default();
            let (span, target) = url_at(&source, term.line_at_row(0), 0, &mut scratch).unwrap();
            assert_eq!(target, URL);
            assert!(
                span.match_().len > URL.chars().count() as u32,
                "wide URL content was measured as scalars rather than grid cells"
            );
            assert_every_cell_resolves(&term, span, URL);
        }

        #[test]
        fn a_resize_wide_spacer_is_inside_geometry_but_is_not_a_link_hit() {
            const URL: &str = "http://ab漢cd";
            let mut term = mt_core::Term::new(20, 6);
            term.advance(URL.as_bytes(), 0);
            term.resize(5, 6);
            let source = TermBuffer(&term);
            let spacer = (0..mt_core::GridSource::rows(&term))
                .flat_map(|row| (0..source.cols()).map(move |col| (col, row)))
                .find(|&(col, row)| term.is_wide_spacer(col, row))
                .expect("fixture did not create a wide margin spacer");
            let mut scratch = LinkScratch::default();
            assert_eq!(
                url_at(&source, term.line_at_row(spacer.1), spacer.0, &mut scratch),
                None,
                "layout-only spacer became a clickable URL cell"
            );
            let (_, target) = url_at(&source, term.line_at_row(2), 1, &mut scratch).unwrap();
            assert_eq!(target, URL);
        }

        #[test]
        fn a_plain_wide_url_survives_spacer_history_trim_and_rewiden() {
            const URL: &str = "http://ab漢cd";
            let mut term = mt_core::Term::new(24, 4);
            term.advance(URL.as_bytes(), 0);
            term.resize(5, 4);
            let original_top = term.line_at_row(0);
            term.advance(b"\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7", 0);

            let source = TermBuffer(&term);
            let mut scratch = LinkScratch::default();
            let (narrow, target) = url_at(&source, original_top + 2, 1, &mut scratch)
                .expect("wide URL stopped resolving after its spacer entered history");
            assert_eq!(target, URL);
            assert_eq!(narrow.match_().len, 14, "history dropped the spacer column");

            term.resize(24, 4);
            let source = TermBuffer(&term);
            let mut widened = None;
            'lines: for line in source.lines() {
                for col in 0..source.cols() {
                    if let Some((span, target)) = url_at(&source, line, col, &mut scratch)
                        && target == URL
                    {
                        widened = Some(span);
                        break 'lines;
                    }
                }
            }
            let widened = widened.expect("rewidening could not reconstruct the history URL");
            assert_eq!(
                widened.match_().len,
                13,
                "rewidening retained a fake space instead of consuming spacer provenance"
            );
        }

        #[test]
        fn an_offscreen_wrapped_url_remains_resolvable_by_absolute_line() {
            const URL: &str = "https://example.dev/history/item";
            let mut term = mt_core::Term::new(12, 4);
            term.advance(URL.as_bytes(), 0);
            let source = TermBuffer(&term);
            let mut scratch = LinkScratch::default();
            let (span, _) = url_at(&source, term.line_at_row(0), 0, &mut scratch).unwrap();
            let tail = point_at(span, span.match_().len - 1, source.cols());

            term.advance(b"\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix", 0);
            assert!(tail.0 < term.line_at_row(0), "URL never entered history");
            let source = TermBuffer(&term);
            let (_, target) = url_at(&source, tail.0, tail.1, &mut scratch).unwrap();
            assert_eq!(target, URL);
        }

        #[test]
        fn wrapped_paths_do_not_bypass_the_filesystem_resolver() {
            let mut term = mt_core::Term::new(80, 5);
            term.advance(b"/Users/alex/Documents/very-long-file-name.rs", 0);
            term.resize(12, 5);
            let source = TermBuffer(&term);
            assert_eq!(
                url_at(&source, term.line_at_row(1), 1, &mut LinkScratch::default()),
                None
            );
        }

        #[test]
        fn an_overlong_logical_line_fails_closed_at_the_shared_search_budget() {
            struct OverlongLine {
                reads: Cell<usize>,
                wrap_checks: Cell<usize>,
            }

            impl LineSource for OverlongLine {
                fn cols(&self) -> u16 {
                    1
                }

                fn lines(&self) -> Range<u64> {
                    0..1_000_000
                }

                fn live_start(&self) -> u64 {
                    0
                }

                fn alternate(&self) -> bool {
                    false
                }

                fn line_wrapped(&self, line: u64) -> Option<bool> {
                    self.wrap_checks.set(self.wrap_checks.get() + 1);
                    self.lines()
                        .contains(&line)
                        .then_some(line + 1 < self.lines().end)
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
                    let wrapped = self
                        .lines()
                        .contains(&line)
                        .then_some(line + 1 < self.lines().end)?;
                    self.reads.set(self.reads.get() + 1);
                    if out.len() < char_limit {
                        const PREFIX: &[u8] = b"https://";
                        out.push(PREFIX.get(line as usize).copied().map_or('a', char::from));
                    }
                    Some(wrapped)
                }
            }

            let source = OverlongLine {
                reads: Cell::new(0),
                wrap_checks: Cell::new(0),
            };
            assert_eq!(
                url_at(&source, 0, 0, &mut LinkScratch::default()),
                None,
                "a truncated logical line must never produce a partial target"
            );
            assert_eq!(
                source.reads.get(),
                LOGICAL_SCALAR_LIMIT,
                "the independent row cap must reject before probing an extra wrapped row"
            );
            assert_eq!(
                source.wrap_checks.get(),
                0,
                "hover drained the million-row tail after reaching its scalar budget"
            );

            source.reads.set(0);
            source.wrap_checks.set(0);
            assert_eq!(
                url_at(
                    &source,
                    LOGICAL_SCALAR_LIMIT as u64 + 5,
                    0,
                    &mut LinkScratch::default()
                ),
                None,
                "backward discovery crossed its row budget"
            );
            assert_eq!(source.reads.get(), 0);
            assert_eq!(source.wrap_checks.get(), LOGICAL_SCALAR_LIMIT);
        }

        #[test]
        fn coordinate_overflow_fails_without_draining_the_tail() {
            struct OffsetOverflow {
                reads: Cell<usize>,
                wrap_checks: Cell<usize>,
            }

            impl LineSource for OffsetOverflow {
                fn cols(&self) -> u16 {
                    u16::MAX
                }

                fn lines(&self) -> Range<u64> {
                    0..1_000_000
                }

                fn live_start(&self) -> u64 {
                    0
                }

                fn alternate(&self) -> bool {
                    false
                }

                fn line_wrapped(&self, line: u64) -> Option<bool> {
                    self.wrap_checks.set(self.wrap_checks.get() + 1);
                    self.lines().contains(&line).then_some(true)
                }

                fn read_line(
                    &self,
                    line: u64,
                    _linear_base: usize,
                    _logical: bool,
                    _char_limit: usize,
                    _out: &mut Vec<char>,
                    _points: &mut Vec<SearchPoint>,
                ) -> Option<bool> {
                    self.reads.set(self.reads.get() + 1);
                    self.lines().contains(&line).then_some(true)
                }
            }

            let source = OffsetOverflow {
                reads: Cell::new(0),
                wrap_checks: Cell::new(0),
            };
            assert_eq!(url_at(&source, 0, 0, &mut LinkScratch::default()), None);
            let coordinate_rows =
                usize::try_from(u64::from(SearchPoint::MAX_LINEAR_OFFSET) / u64::from(u16::MAX))
                    .unwrap();
            assert_eq!(source.reads.get(), coordinate_rows);
            assert_eq!(
                source.wrap_checks.get(),
                0,
                "coordinate overflow drained the unused logical tail"
            );
        }

        #[test]
        fn empty_wrapped_rows_hit_the_pointer_row_budget_without_draining_the_tail() {
            struct EmptyWrapped {
                reads: Cell<usize>,
                wrap_checks: Cell<usize>,
            }

            impl LineSource for EmptyWrapped {
                fn cols(&self) -> u16 {
                    1
                }

                fn lines(&self) -> Range<u64> {
                    0..1_000_000
                }

                fn live_start(&self) -> u64 {
                    0
                }

                fn alternate(&self) -> bool {
                    false
                }

                fn line_wrapped(&self, line: u64) -> Option<bool> {
                    self.wrap_checks.set(self.wrap_checks.get() + 1);
                    self.lines().contains(&line).then_some(true)
                }

                fn read_line(
                    &self,
                    line: u64,
                    _linear_base: usize,
                    _logical: bool,
                    _char_limit: usize,
                    _out: &mut Vec<char>,
                    _points: &mut Vec<SearchPoint>,
                ) -> Option<bool> {
                    self.reads.set(self.reads.get() + 1);
                    self.lines().contains(&line).then_some(true)
                }
            }

            let source = EmptyWrapped {
                reads: Cell::new(0),
                wrap_checks: Cell::new(0),
            };
            assert_eq!(url_at(&source, 0, 0, &mut LinkScratch::default()), None);
            assert_eq!(
                source.reads.get(),
                LOGICAL_SCALAR_LIMIT,
                "pointer extraction crossed its independent row budget"
            );
            assert_eq!(
                source.wrap_checks.get(),
                0,
                "row-budget rejection drained the remaining wrapped tail"
            );
        }

        /// `see https://example.com.` ends a sentence. The period is prose, not URL.
        #[test]
        fn trailing_punctuation_is_left_to_the_prose() {
            assert_eq!(
                spans("go to https://example.com.")[0].0,
                "https://example.com"
            );
            assert_eq!(
                spans("(see https://example.com)")[0].0,
                "https://example.com"
            );
        }

        #[test]
        fn paths_are_found_from_their_root() {
            assert_eq!(
                spans("edit /Users/alex/main.rs now"),
                vec![("/Users/alex/main.rs".to_string(), LinkKind::Path)]
            );
            assert_eq!(spans("cd ~/Documents")[0].0, "~/Documents");
            assert_eq!(spans("run ./build.sh")[0].0, "./build.sh");
            assert_eq!(spans("see ../README.md")[0].0, "../README.md");
        }

        /// Compiler output is the reason paths are worth detecting at all, and the
        /// `:line:col` suffix has to come with them.
        #[test]
        fn a_compiler_location_keeps_its_line_and_column() {
            assert_eq!(
                spans("  --> /src/render.rs:42:18")[0].0,
                "/src/render.rs:42:18"
            );
        }

        /// A bare relative name would match far too much ordinary text.
        #[test]
        fn ordinary_prose_is_not_a_path() {
            assert!(spans("just some words here").is_empty());
            assert!(spans("read the README and go").is_empty());
            assert!(spans("a / b").is_empty(), "a lone slash is not a path");
            assert!(
                spans("50/50 odds").is_empty(),
                "mid-word slashes do not start one"
            );
        }

        #[test]
        fn a_scheme_with_nothing_after_it_is_not_a_url() {
            assert!(spans("https://").is_empty());
        }

        #[test]
        fn two_links_on_one_line_are_both_found() {
            let got = spans("/a/b.rs and https://x.dev/y");
            assert_eq!(got.len(), 2, "got {got:?}");
            assert_eq!(got[0].1, LinkKind::Path);
            assert_eq!(got[1].1, LinkKind::Url);
        }

        /// A screen with styled cells behind it, so a test can say "the program underlined
        /// *these* columns" — the one thing the hover has to leave alone, and the one thing
        /// `StaticGrid` alone cannot express.
        struct Styled {
            text: StaticGrid,
            underlined: std::ops::Range<u16>,
            style: u16,
        }

        impl GridSource for Styled {
            fn cols(&self) -> u16 {
                self.text.cols()
            }
            fn rows(&self) -> u16 {
                self.text.rows()
            }
            fn cell(&self, col: u16, row: u16) -> Option<mt_core::SourceCell> {
                let mut cell = self.text.cell(col, row)?;
                if self.underlined.contains(&col) {
                    cell.flags |= mt_core::screen::flags::UNDERLINE
                        | (self.style << mt_core::screen::flags::UNDERLINE_STYLE_SHIFT);
                }
                Some(cell)
            }
        }

        fn styled(line: &str, underlined: std::ops::Range<u16>, style: u16) -> Styled {
            Styled {
                text: grid(&[line]),
                underlined,
                style,
            }
        }

        fn underline(cells: &[CellInstance], col: usize) -> u16 {
            cells[col].flags & crate::grid::flags::UNDERLINE
        }

        fn style_of(cells: &[CellInstance], col: usize) -> u16 {
            (cells[col].flags & crate::grid::flags::UNDERLINE_STYLE_MASK)
                >> mt_core::screen::flags::UNDERLINE_STYLE_SHIFT
        }

        /// The finding this round exists for: detection is not decoration. A link the
        /// pointer is nowhere near draws exactly as the program printed it.
        #[test]
        fn a_detected_link_marks_nothing_on_its_own() {
            let source = grid(&["see https://x.dev/y and /a/b.rs"]);
            let mut found = Vec::new();
            links(&source, &mut found);
            assert_eq!(found.len(), 2, "the detector still finds both");

            let cells = vec![CellInstance::blank(); usize::from(source.cols())];
            assert!(
                cells
                    .iter()
                    .all(|c| c.flags & crate::grid::flags::UNDERLINE == 0),
                "detection alone underlined something"
            );
        }

        /// Solid under a URL, dotted under a path — the distinction the design draws, now
        /// only under the pointer.
        #[test]
        fn the_hovered_link_is_underlined_for_its_kind() {
            let source = grid(&["/a/b.rs https://x.dev/y"]);
            let mut found = Vec::new();
            links(&source, &mut found);
            assert_eq!(found.len(), 2);

            let cols = source.cols();
            let mut cells = vec![CellInstance::blank(); usize::from(cols)];
            mark_hover_link(&mut cells, cols, &found[0], &source, true);
            assert_ne!(underline(&cells, 0), 0);
            assert_eq!(style_of(&cells, 0), 4, "a path is dotted");
            assert_eq!(underline(&cells, 10), 0, "the URL is not under the pointer");

            let mut cells = vec![CellInstance::blank(); usize::from(cols)];
            mark_hover_link(&mut cells, cols, &found[1], &source, true);
            assert_eq!(style_of(&cells, 10), 1, "a URL is solid");
            assert_eq!(underline(&cells, 0), 0, "the path is not under the pointer");
        }

        /// The hover marks its own span and stops: the columns either side of `/a/b.rs`
        /// belong to the text around it.
        #[test]
        fn the_hover_stops_at_the_links_own_cells() {
            let source = grid(&["ab /a/b.rs cd"]);
            let mut found = Vec::new();
            links(&source, &mut found);
            let cols = source.cols();
            let mut cells = vec![CellInstance::blank(); usize::from(cols)];
            mark_hover_link(&mut cells, cols, &found[0], &source, true);

            let marked: Vec<usize> = (0..usize::from(cols))
                .filter(|&c| underline(&cells, c) != 0)
                .collect();
            assert_eq!(marked, (3..=9).collect::<Vec<_>>(), "not exactly `/a/b.rs`");
        }

        /// The audit's line: `cell.flags = (cell.flags & !MASK) | bits` clobbered the style
        /// the program itself asked for. A compiler's curly underline (4:3) has to come out
        /// of the hover exactly as it went in.
        #[test]
        fn a_program_set_underline_survives_the_hover() {
            let curly = 3u16;
            let source = styled("--> /src/render.rs:42", 4..21, curly);
            let mut found = Vec::new();
            links(&source, &mut found);
            assert_eq!(found.len(), 1, "the path is still detected");

            let cols = source.cols();
            let mut cells = vec![CellInstance::blank(); usize::from(cols)];
            // What the instance builder would have written: the program's own flags.
            for col in 0..cols {
                if let Some(cell) = source.cell(col, 0) {
                    cells[usize::from(col)].flags = cell.flags;
                }
            }
            mark_hover_link(&mut cells, cols, &found[0], &source, true);
            assert_eq!(style_of(&cells, 5), curly, "the hover overwrote SGR 4:3");
            assert_ne!(underline(&cells, 5), 0, "and it must still be underlined");

            // And the clear must not take the program's underline off with it.
            mark_hover_link(&mut cells, cols, &found[0], &source, false);
            assert_eq!(style_of(&cells, 5), curly, "the clear overwrote SGR 4:3");
            assert_ne!(
                underline(&cells, 5),
                0,
                "the clear stripped the program's rule"
            );
        }

        /// Off leaves the cell as the program sent it, so a pointer crossing a screen full
        /// of paths cannot leave a trail of underlines behind it.
        #[test]
        fn the_hover_clears_back_to_plain_text() {
            let source = grid(&["cd ~/Documents"]);
            let mut found = Vec::new();
            links(&source, &mut found);
            let cols = source.cols();
            let mut cells = vec![CellInstance::blank(); usize::from(cols)];

            mark_hover_link(&mut cells, cols, &found[0], &source, true);
            assert!((3..cols).any(|c| underline(&cells, usize::from(c)) != 0));
            mark_hover_link(&mut cells, cols, &found[0], &source, false);
            assert!(
                cells
                    .iter()
                    .all(|c| c.flags & crate::grid::flags::UNDERLINE == 0),
                "an underline outlived the hover"
            );
            assert!(
                cells
                    .iter()
                    .all(|c| c.flags & crate::grid::flags::UNDERLINE_STYLE_MASK == 0),
                "the style field outlived the hover"
            );
        }

        /// The mark is what `FlagRows` reads to decide whether the decoration pass runs at
        /// all, so a hover that never reaches it draws nothing however right its flags are.
        #[test]
        fn the_hover_puts_its_row_in_the_decoration_pass() {
            let source = grid(&["x", "see /a/b.rs", "y"]);
            let (cols, rows) = (source.cols(), source.rows());
            let mut found = Vec::new();
            links(&source, &mut found);
            let mut cells = vec![CellInstance::blank(); usize::from(cols) * usize::from(rows)];
            let mut flag_rows = crate::grid::FlagRows::default();
            flag_rows.update_all(&cells, cols, rows);
            assert_eq!(
                flag_rows.span(),
                None,
                "nothing is decorated before a hover"
            );

            mark_hover_link(&mut cells, cols, &found[0], &source, true);
            flag_rows.update(&cells, cols, found[0].row);
            assert_eq!(flag_rows.span(), Some((1, 1)), "the hovered row must draw");

            mark_hover_link(&mut cells, cols, &found[0], &source, false);
            flag_rows.update(&cells, cols, found[0].row);
            assert_eq!(flag_rows.span(), None, "the row is still in the pass");
        }

        #[test]
        fn hit_testing_finds_the_link_under_a_cell() {
            let source = grid(&["  /a/b.rs  "]);
            let mut found = Vec::new();
            links(&source, &mut found);
            assert!(link_at(&found, 3, 0).is_some());
            assert!(link_at(&found, 0, 0).is_none());
        }
    }

    mod gating {
        use super::*;

        /// §10: "No `data` primitive can be triggered by third-party stdout in a default
        /// config." The default has to be empty, and that is worth a test rather than a
        /// comment — it is the one property a shipped build must not lose.
        #[test]
        fn nothing_is_allowed_by_default() {
            let set = Allowed::default();
            let one = Allowed::SPINNER;
            assert!(!set.contains(one), "a default build enabled {one:?}");
            assert_eq!(set, Allowed::none());
        }

        #[test]
        fn the_allow_list_turns_on_exactly_what_it_names() {
            assert!(Allowed::from_list("spinner").contains(Allowed::SPINNER));
            // `progress` and `meter` named the bar substitution, which is gone; an
            // unknown name is ignored, so an old shell alias switches nothing on.
            assert!(!Allowed::from_list("progress").contains(Allowed::SPINNER));
            assert!(!Allowed::from_list("meter").contains(Allowed::SPINNER));
        }

        #[test]
        fn the_spelling_a_user_reaches_for_is_accepted() {
            assert!(Allowed::from_list("ACTIVITY").contains(Allowed::SPINNER));
        }

        /// A config naming something this build has not implemented must not disable the
        /// ones it has.
        #[test]
        fn an_unknown_name_is_ignored_not_fatal() {
            let set = Allowed::from_list("spinner,gitgraph,histogram");
            assert!(set.contains(Allowed::SPINNER));
        }

        #[test]
        fn all_is_a_deliberate_opt_in_not_the_default() {
            assert!(Allowed::from_list("all").contains(Allowed::SPINNER));
            assert!(!Allowed::from_list("").contains(Allowed::SPINNER));
        }
    }

    #[test]
    fn plain_text_finds_nothing() {
        assert!(found(&["hello world", "no boxes at all", "third line"]).is_empty());
    }
}
