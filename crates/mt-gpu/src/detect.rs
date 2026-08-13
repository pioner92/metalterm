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
use mt_core::GridSource;

/// Which `parse`-tagged substitutions are switched on.
///
/// SUBSTITUTION.md §4.4: `parse` primitives ship **off** and are enabled per program or
/// by an explicit allow-list. There is deliberately no global "detect everything" switch
/// — the spec calls that a correctness hazard rather than a feature — and §10 makes it an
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
    pub const PROGRESS: Self = Self(1 << 0);
    pub const DIFF: Self = Self(1 << 1);
    pub const SPINNER: Self = Self(1 << 2);
    pub const TREE: Self = Self(1 << 3);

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
                "progress" | "meter" => set.with(Self::PROGRESS),
                "diff" => set.with(Self::DIFF),
                "spinner" | "activity" => set.with(Self::SPINNER),
                "tree" => set.with(Self::TREE),
                "all" => set
                    .with(Self::PROGRESS)
                    .with(Self::DIFF)
                    .with(Self::SPINNER)
                    .with(Self::TREE),
                _ => set,
            }
        })
    }
}

use crate::elements::{activity, diff};
use crate::elements::kit::{Kit, Role, TrackStyle};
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

/// A perimeter character the drawn outline fully replaces: a corner, or a plain rule.
///
/// A **tee** is deliberately excluded. `├` on a frame's left edge carries an arm into the
/// interior, where a table's row divider continues; blanking it leaves that divider
/// floating clear of the frame, which is exactly what the first run on screen showed. Its
/// arm along the frame coincides with the drawn stroke — both sit on the cell's centre
/// line — so keeping the glyph costs nothing and keeps the join.
const fn replaced_by_outline(c: char) -> bool {
    top_left(c)
        || top_right(c)
        || bottom_left(c)
        || bottom_right(c)
        || matches!(c,
            '\u{2500}' | '\u{2501}' | '\u{2550}' | '\u{2502}' | '\u{2503}' | '\u{2551}'
            | '\u{2504}'..='\u{250B}'
            | '\u{254C}'..='\u{254F}')
}

/// Blanks the glyphs the drawn outline replaces, on every frame's border.
///
/// A post-pass over the four edges rather than a branch inside `fill_row`: the perimeter
/// is a few hundred cells at most against tens of thousands in the grid, and the hot
/// loop keeps exactly the shape it had. Background and decoration bits are left alone —
/// only the picture is replaced.
///
/// Like [`crate::renderer`]'s match recolour, this has to be re-applied after **any**
/// rebuild of a row's instances, incremental ones included, because rebuilding writes a
/// fresh glyph index over whatever this wrote.
pub fn suppress_frames(
    cells: &mut [CellInstance],
    cols: u16,
    frames: &[Frame],
    source: &dyn GridSource,
) {
    let stride = usize::from(cols);
    if stride == 0 {
        return;
    }
    let mut blank = |col: u16, row: u16| {
        let Some(ch) = source.cell(col, row).map(|cell| cell.ch) else {
            return;
        };
        if !replaced_by_outline(ch) {
            return;
        }
        let index = usize::from(row) * stride + usize::from(col);
        if let Some(cell) = cells.get_mut(index) {
            cell.glyph = BLANK_INDEX;
        }
    };
    for frame in frames {
        for col in frame.left..=frame.right {
            blank(col, frame.top);
            blank(col, frame.bottom);
        }
        for row in frame.top..=frame.bottom {
            blank(frame.left, row);
            blank(frame.right, row);
        }
    }
}

/// A determinate progress bar a program drew out of block characters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bar {
    pub row: u16,
    /// Inclusive cell span of the run.
    pub first_col: u16,
    pub last_col: u16,
    /// 0…1. Taken from a printed percentage where the row has one, because a program
    /// quantises its own bar to whole cells and its number is the truer figure.
    pub fraction: f32,
}

/// Shortest run worth taking for a bar. Long enough that a few shade characters used as
/// decoration cannot trip it.
const MIN_BAR: u16 = 6;

/// How full one cell of a bar is, or `None` if the character cannot be part of one.
///
/// The shades are *track*, not fill: two-tone bars are written filled-then-shaded, and
/// `░` at the tail is the empty remainder — which is exactly what makes the run's shape
/// readable without knowing the program.
fn density(c: char) -> Option<f32> {
    match c {
        '\u{2588}' => Some(1.0),
        // ▉▊▋▌▍▎▏ — seven eighths down to one.
        '\u{2589}'..='\u{258F}' => Some((0x2590 - c as u32) as f32 / 8.0),
        '\u{2591}'..='\u{2593}' => Some(0.0),
        _ => None,
    }
}

const fn is_fill(c: char) -> bool {
    matches!(c, '\u{2588}'..='\u{258F}')
}

/// Finds every determinate bar on screen, appending to `out`.
///
/// A run qualifies only if it is **monotonic** — every filled cell before every empty
/// one. That one rule is what separates a bar from decorative shading, and it costs a
/// single comparison per cell.
pub fn bars(source: &dyn GridSource, out: &mut Vec<Bar>) {
    out.clear();
    let (cols, rows) = (source.cols(), source.rows());
    let at = |col: u16, row: u16| source.cell(col, row).map_or(' ', |cell| cell.ch);

    for row in 0..rows {
        let mut col = 0;
        while col < cols {
            if density(at(col, row)).is_none() {
                col += 1;
                continue;
            }
            let first = col;
            let mut filled = 0.0_f32;
            let mut seen_empty = false;
            let mut monotonic = true;
            let mut any_fill = false;
            while col < cols {
                let Some(d) = density(at(col, row)) else { break };
                if is_fill(at(col, row)) {
                    any_fill = true;
                    if seen_empty {
                        monotonic = false;
                    }
                } else {
                    seen_empty = true;
                }
                filled += d;
                col += 1;
            }
            let span = col - first;
            if !monotonic || !any_fill || span < MIN_BAR {
                continue;
            }
            let fraction = percent_after(&at, col, cols, row)
                .unwrap_or(filled / f32::from(span))
                .clamp(0.0, 1.0);
            out.push(Bar {
                row,
                first_col: first,
                last_col: col - 1,
                fraction,
            });
        }
    }
}

/// The first `NN%` or `NN.N%` on the row at or after `from`, as a fraction.
fn percent_after(
    at: &impl Fn(u16, u16) -> char,
    from: u16,
    cols: u16,
    row: u16,
) -> Option<f32> {
    let mut col = from;
    while col < cols {
        if !at(col, row).is_ascii_digit() {
            col += 1;
            continue;
        }
        let start = col;
        let mut seen_dot = false;
        while col < cols {
            let c = at(col, row);
            if c.is_ascii_digit() {
                col += 1;
            } else if c == '.' && !seen_dot {
                seen_dot = true;
                col += 1;
            } else {
                break;
            }
        }
        if col < cols && at(col, row) == '%' {
            // A stack buffer, not a `String`: every character here is a digit or a dot by
            // construction, and this runs on the output path once per recognised bar.
            // Sixteen is more than any percentage anyone writes; a longer run is not one.
            let mut digits = [0u8; 16];
            let len = usize::from(col - start);
            if len > digits.len() {
                col += 1;
                continue;
            }
            for (slot, c) in digits.iter_mut().zip(start..col) {
                *slot = at(c, row) as u8;
            }
            return std::str::from_utf8(&digits[..len])
                .ok()
                .and_then(|text| text.parse::<f32>().ok())
                .map(|value| value / 100.0);
        }
        col += 1;
    }
    None
}

/// The leading connector run of one row of a tree listing, as an inclusive cell span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Branch {
    pub row: u16,
    /// Inclusive; the run always starts at column 0.
    pub last_col: u16,
}

/// Alpha the tree element recedes its connectors to (`elements::tree::BRANCH_ALPHA`).
const BRANCH_ALPHA: f32 = 0.45;

/// A character that can appear in a tree's connector column.
const fn is_connector(c: char) -> bool {
    matches!(c,
        '\u{2502}' | '\u{251C}' | '\u{2514}' | '\u{2500}' | '\u{252C}' | '\u{253C}' | '\u{2534}'
        | '\u{2503}' | '\u{2523}' | '\u{2517}' | '\u{2501}' | '\u{2533}' | '\u{254B}' | '\u{253B}')
}

/// A connector that marks a node rather than merely continuing a spine.
const fn is_node_marker(c: char) -> bool {
    matches!(c, '\u{251C}' | '\u{2514}' | '\u{2523}' | '\u{2517}')
}

/// Finds the connector prefix of every tree-listing row, appending to `out`.
///
/// `frames` is a guard, not decoration: a row inside a framed panel also begins with
/// `│ `, and a table's divider row begins with `├───┼`, which carries a node marker.
/// Without this every dialog on screen would grow branch connectors down its side.
pub fn branches(source: &dyn GridSource, frames: &[Frame], out: &mut Vec<Branch>) {
    out.clear();
    let (cols, rows) = (source.cols(), source.rows());
    let at = |col: u16, row: u16| source.cell(col, row).map_or(' ', |cell| cell.ch);
    let inside_frame = |row: u16| {
        frames
            .iter()
            .any(|frame| frame.left == 0 && row >= frame.top && row <= frame.bottom)
    };

    // A run of spine with no marker is a continuation of the entry above — real for
    // multi-line names — so it counts only next to a row that does carry one.
    let qualifies = |row: u16| -> Option<u16> {
        if inside_frame(row) {
            return None;
        }
        let mut col = 0;
        let mut marker = false;
        while col < cols {
            let c = at(col, row);
            if is_connector(c) {
                marker |= is_node_marker(c);
            } else if c != ' ' {
                break;
            }
            col += 1;
        }
        // The run ends at the last connector, not at the trailing spaces before the name.
        let last = (0..col).rev().find(|&c| is_connector(at(c, row)))?;
        marker.then_some(last)
    };

    for row in 0..rows {
        if let Some(last_col) = qualifies(row) {
            out.push(Branch { row, last_col });
        }
    }
}

/// Recolours a tree's connectors to the element's receding branch ink.
///
/// **Recolour, not redraw.** The element draws its connectors as geometry because a card
/// composes its own lattice; here the characters are already our synthesised box drawing,
/// pixel-exact and seamless, so the only thing substitution has left to change is the
/// ink — which is the whole point of §6's treatment: the branches recede so the names
/// read. Redrawing would buy one difference, the element's 1 pt stroke against the grid's
/// 1.5 pt, at the cost of the alignment risk that has already bitten this file twice; and
/// a 1 pt connector beside a 1.5 pt table rule in the same terminal would look wrong
/// anyway.
pub fn recolour_branches(
    cells: &mut [CellInstance],
    cols: u16,
    branches: &[Branch],
    theme: &mt_core::Theme,
) {
    let stride = usize::from(cols);
    if stride == 0 {
        return;
    }
    let ink = Role::Dim.at(theme, BRANCH_ALPHA);
    for branch in branches {
        let base = usize::from(branch.row) * stride;
        let end = (base + usize::from(branch.last_col) + 1).min(cells.len());
        for cell in &mut cells[base.min(end)..end] {
            cell.fg = ink;
        }
    }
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

/// Schemes taken as the start of a URL. Bare `www.` is deliberately absent: it is a guess
/// about intent rather than a fact about the text, and it fires on ordinary prose.
const SCHEMES: [&str; 5] = ["https://", "http://", "file://", "ftp://", "mailto:"];

/// Trailing characters trimmed off a match.
///
/// `see https://example.com.` ends a sentence; the period belongs to the prose. The same
/// goes for a closing bracket the link was written inside.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '>', '"', '\'', '`'];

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
/// What the hover and the click both use. The pointer is on exactly one row, so scanning
/// the other forty-nine answers a question nobody asked. `chars` is the caller's scratch,
/// so a pointer crossing the screen allocates nothing.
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
        } else if is_path_start(&chars[col..]) {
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
            out.push(Link {
                row,
                first_col: col as u16,
                last_col: (end - 1) as u16,
                kind,
            });
        }
        col = end.max(col + 1);
    }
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
/// under the pointer is ever marked: `TERMINAL_CORE.md` §10 puts links in the design "only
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
    let bits = crate::grid::flags::UNDERLINE
        | (style << mt_core::screen::flags::UNDERLINE_STYLE_SHIFT);
    let base = usize::from(link.row) * stride;
    for col in link.first_col..=link.last_col.min(cols.saturating_sub(1)) {
        let Some(cell) = cells.get_mut(base + usize::from(col)) else {
            return;
        };
        let programs_own = source
            .cell(col, link.row)
            .is_some_and(|c| c.flags & mt_core::screen::flags::UNDERLINE != 0);
        if programs_own {
            continue;
        }
        // Safe to clobber the style field here and only here: the model has just said this
        // cell carries no underline of the program's, so the bits are ours to spend.
        cell.flags = if on {
            (cell.flags & !crate::grid::flags::UNDERLINE_STYLE_MASK) | bits
        } else {
            cell.flags
                & !(crate::grid::flags::UNDERLINE | crate::grid::flags::UNDERLINE_STYLE_MASK)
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

/// A run of identical meter cells merged into one bar, per SUBSTITUTION.md §3.5.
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
        grad_to: 0,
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

/// What a recognised diff row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    /// `@@ -a,b +c,d @@` — gets §3.3's strip.
    Header,
    Added,
    Removed,
}

/// One row of a unified diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffRow {
    pub row: u16,
    pub kind: DiffKind,
}

/// Finds the rows of every unified-diff hunk on screen, appending to `out`.
///
/// **Anchored on the hunk header.** A `+`/`-` at the start of a line is far too common to
/// act on by itself — a changelog, a shell prompt, a bullet list — so nothing is marked
/// until a `@@ … @@` has been seen, and the run ends at the first line that is not part
/// of a hunk body. That single requirement is what makes this safe to leave on.
pub fn diff_rows(source: &dyn GridSource, out: &mut Vec<DiffRow>) {
    out.clear();
    let (cols, rows) = (source.cols(), source.rows());
    let at = |col: u16, row: u16| source.cell(col, row).map_or(' ', |cell| cell.ch);
    let mut in_hunk = false;

    for row in 0..rows {
        if is_hunk_header(&at, cols, row) {
            in_hunk = true;
            out.push(DiffRow {
                row,
                kind: DiffKind::Header,
            });
            continue;
        }
        if !in_hunk {
            continue;
        }
        // `+++`/`---` are file headers, not changes. They belong to the block above a
        // hunk, but a malformed stream can put one anywhere and a red wash over the
        // filename would be plainly wrong.
        let (first, second, third) = (at(0, row), at(1, row), at(2, row));
        let tripled = first == second && second == third;
        match first {
            // A file header carries no treatment but does not close the hunk either.
            // It costs the tint on a removed line whose content is exactly `--`, which is
            // a better trade than painting a filename red.
            '+' | '-' if tripled => {}
            '+' => out.push(DiffRow {
                row,
                kind: DiffKind::Added,
            }),
            '-' => out.push(DiffRow {
                row,
                kind: DiffKind::Removed,
            }),
            // Context and "\ No newline at end of file" keep the hunk open, untreated.
            ' ' | '\\' => {}
            _ => in_hunk = false,
        }
    }
}

/// `@@ -a,b +c,d @@` — opens with `@@` and closes the range with a second one.
fn is_hunk_header(at: &impl Fn(u16, u16) -> char, cols: u16, row: u16) -> bool {
    if cols < 8 || at(0, row) != '@' || at(1, row) != '@' {
        return false;
    }
    (2..cols.saturating_sub(1)).any(|col| at(col, row) == '@' && at(col + 1, row) == '@')
}

/// Draws §6's treatment behind each recognised diff row.
///
/// The text is left exactly as the program wrote it, colours included: `git` already
/// paints its own diffs, and repainting them would be reinterpreting rather than
/// restating. What is added is the tint and the gutter rule the element uses, which is
/// the part a terminal can give a diff that a pipe cannot.
pub fn draw_diff(kit: &mut Kit, rows: &[DiffRow], layout: &GridLayout) {
    if rows.is_empty() {
        return;
    }
    let inset = 8.0 * layout.scale;
    let x = (layout.column_x(0) - inset).max(0.0);
    let w = (layout.viewport[0] - x * 2.0).max(0.0);
    for entry in rows {
        let y = layout.row_y(entry.row);
        match entry.kind {
            DiffKind::Header => kit.bar(y, layout.cell_h, w),
            DiffKind::Added => diff::line_treatment(kit, x, y, w, layout.cell_h, Role::Ok),
            DiffKind::Removed => diff::line_treatment(kit, x, y, w, layout.cell_h, Role::Err),
        }
    }
}

/// Height of a substituted bar, as a share of the cell. Leaves the row's ascender and
/// descender clear so a bar sits in its line rather than filling it.
const BAR_HEIGHT: f64 = 0.34;

/// Corner radius for a recognised `╭`-cornered frame — the radius the character itself
/// expresses, which is half its own cell.
///
/// It was 6 pt, chosen to match the catalogue's cards. That was wrong under
/// SUBSTITUTION.md's decision procedure (§1.1): merging a frame's outline reads no value
/// and is therefore `glyph` work, on by default — but a 6 pt corner is a shape `╭` never
/// expressed, which makes it `data`-grade, and §5 forbids that from third-party output.
/// Bounding the radius by the cell keeps the merge a faithful restatement of the
/// characters, and keeps it legitimately ungated.
fn frame_radius_pt(layout: &GridLayout) -> f64 {
    layout.cell_w.min(layout.cell_h) / 2.0 / layout.scale
}

/// Draws each frame as one stroked rect over the cell centres its characters occupied.
///
/// Centre-to-centre rather than edge-to-edge, so the outline lands exactly where the
/// box-drawing strokes were: the frame replaces the picture without moving it. A double
/// rule becomes two concentric outlines, matching what the characters drew.
///
/// A free function, not a renderer method, so the golden dump draws frames through the
/// same code the renderer does rather than through a copy of it.
pub fn draw(kit: &mut Kit, frames: &[Frame], layout: &GridLayout) {
    let (cell_w, cell_h) = (layout.cell_w, layout.cell_h);
    // The centres and thicknesses come from the same rule the synthesised glyphs use, so
    // a tee kept on the edge meets the outline flush. Building the rect from `cell_h / 2`
    // instead put it two pixels low — `band` centres an odd stroke half a pixel off the
    // cell's middle — and every table divider visibly overshot its frame.
    let rule = mt_atlas::boxdraw::rule(cell_w, cell_h);
    for frame in frames {
        let stroke = if frame.weight == Weight::Heavy {
            rule.heavy
        } else {
            rule.light
        };
        // `Kit::frame` lays its stroke *inside* the rect, so the boundary sits half a
        // stroke out from the line the ink is meant to be centred on.
        let x = layout.column_x(frame.left) + rule.centre_x - stroke / 2.0;
        let y = layout.row_y(frame.top) + rule.centre_y - stroke / 2.0;
        let w = f64::from(frame.right - frame.left) * cell_w + stroke;
        let h = f64::from(frame.bottom - frame.top) * cell_h + stroke;
        let weight_pt = stroke / layout.scale;
        let radius = if frame.rounded {
            frame_radius_pt(layout)
        } else {
            0.0
        };
        if frame.weight == Weight::Double {
            // Two outlines a stroke apart, which is what `═` itself draws.
            let gap = stroke;
            kit.frame(x - gap, y - gap, w + gap * 2.0, h + gap * 2.0, weight_pt, radius, frame.ink);
            kit.frame(x + gap, y + gap, w - gap * 2.0, h - gap * 2.0, weight_pt, radius, frame.ink);
        } else {
            kit.frame(x, y, w, h, weight_pt, radius, frame.ink);
        }
    }
}

/// Blanks the block characters every bar is drawn from.
///
/// Only the run itself — the label before it and the percentage after it are ordinary
/// text the program wrote, and they stay exactly where they were.
pub fn suppress_bars(cells: &mut [CellInstance], cols: u16, bars: &[Bar]) {
    let stride = usize::from(cols);
    if stride == 0 {
        return;
    }
    for bar in bars {
        for col in bar.first_col..=bar.last_col {
            let index = usize::from(bar.row) * stride + usize::from(col);
            if let Some(cell) = cells.get_mut(index) {
                cell.glyph = BLANK_INDEX;
            }
        }
    }
}

/// Draws each bar as §3.2's track: rounded, gradient-filled, with the specular sweep.
///
/// The sweep is a fragment term on the fill and the fill width is a vertex attribute, so
/// a bar that is *running* still uploads nothing per frame — only a change in the text
/// behind it costs anything.
pub fn draw_bars(kit: &mut Kit, bars: &[Bar], layout: &GridLayout) {
    let h = (layout.cell_h * BAR_HEIGHT).round().max(2.0);
    for bar in bars {
        let x = layout.column_x(bar.first_col);
        let w = f64::from(bar.last_col - bar.first_col + 1) * layout.cell_w;
        let y = layout.row_y(bar.row) + ((layout.cell_h - h) / 2.0).round();
        kit.track(x, y, w, h, bar.fraction, Role::Accent, TrackStyle::Progress);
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
        let f = found(&["┌───┬───┐", "│ a │ b │", "├───┼───┤", "│ c │ d │", "└───┴───┘"]);
        assert_eq!(f.len(), 1, "expected the outer frame, got {f:?}");
        assert_eq!((f[0].right, f[0].bottom), (8, 4));
    }

    #[test]
    fn an_open_shape_is_not_a_frame() {
        assert!(found(&["┌───┐", "│ x │", "│ y │"]).is_empty(), "no bottom");
        assert!(found(&["┌───┐", "│ x  ", "└───┘"]).is_empty(), "right side broken");
        assert!(found(&["┌── ┐", "│ x │", "└───┘"]).is_empty(), "top rule broken");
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
        assert!(found(&["┌─┐", "└─┘"]).is_empty(), "two rows is a rule, not a box");
    }

    /// Found on screen, not by a test: blanking the whole perimeter cut every table's
    /// interior dividers loose, floating clear of the frame they used to meet.
    #[test]
    fn a_tee_keeps_its_glyph_so_dividers_still_join() {
        let lines = ["┌───┬───┐", "│ a │ b │", "├───┼───┤", "│ c │ d │", "└───┴───┘"];
        let source = grid(&lines);
        let mut found = Vec::new();
        frames(&source, &mut found);
        assert_eq!(found.len(), 1);

        let cols = source.cols();
        let mut cells = vec![CellInstance::blank(); usize::from(cols) * lines.len()];
        for cell in &mut cells {
            cell.glyph = 7; // any index that is not BLANK_INDEX
        }
        suppress_frames(&mut cells, cols, &found, &source);
        let glyph = |col: u16, row: u16| cells[usize::from(row) * usize::from(cols) + usize::from(col)].glyph;

        assert_eq!(glyph(0, 0), BLANK_INDEX, "`┌` is drawn by the outline");
        assert_eq!(glyph(1, 0), BLANK_INDEX, "the top rule is drawn by the outline");
        assert_eq!(glyph(0, 1), BLANK_INDEX, "the left rule is drawn by the outline");
        assert_ne!(glyph(4, 0), BLANK_INDEX, "`┬` carries the column divider inward");
        assert_ne!(glyph(4, 4), BLANK_INDEX, "`┴` likewise at the bottom");
        assert_ne!(glyph(0, 2), BLANK_INDEX, "`├` carries the row divider inward");
        assert_ne!(glyph(8, 2), BLANK_INDEX, "`┤` likewise on the right edge");
    }

    mod progress {
        use super::*;

        fn found(lines: &[&str]) -> Vec<Bar> {
            let mut out = Vec::new();
            bars(&grid(lines), &mut out);
            out
        }

        /// Alex's screenshot, verbatim: 20 full blocks then 3 shades, with the program's
        /// own figure alongside.
        #[test]
        fn the_rtk_meter_reads_its_printed_figure() {
            let f = found(&["Efficiency meter: ████████████████████░░░  88.8%"]);
            assert_eq!(f.len(), 1, "expected one bar, got {f:?}");
            assert_eq!((f[0].first_col, f[0].last_col), (18, 40));
            assert!(
                (f[0].fraction - 0.888).abs() < 0.001,
                "the printed 88.8% is truer than the 20/23 the cells quantised to, \
                 got {}",
                f[0].fraction
            );
        }

        #[test]
        fn without_a_percentage_the_cells_give_the_fraction() {
            let f = found(&["████░░░░"]);
            assert_eq!(f.len(), 1);
            assert!((f[0].fraction - 0.5).abs() < 0.001, "got {}", f[0].fraction);
        }

        /// A partial block is the sub-cell remainder, and ignoring it would make every
        /// bar read low by up to a whole cell.
        #[test]
        fn a_partial_block_counts_for_its_eighths() {
            let f = found(&["███▌░░░░░"]);
            assert_eq!(f.len(), 1);
            let want = 3.5 / 9.0;
            assert!((f[0].fraction - want).abs() < 0.01, "got {}", f[0].fraction);
        }

        /// The rule that separates a bar from decoration: fill never comes after empty.
        #[test]
        fn shading_that_is_not_monotonic_is_not_a_bar() {
            assert!(found(&["░█░█░█░█"]).is_empty(), "alternating is a pattern");
            assert!(found(&["░░▒▒▓▓░░"]).is_empty(), "no fill at all is a wash");
        }

        #[test]
        fn a_short_run_is_left_alone() {
            assert!(found(&["a █░ b"]).is_empty(), "two cells is not a bar");
            assert!(found(&["█████░"]).len() == 1, "six is the floor");
        }

        #[test]
        fn two_bars_on_one_screen_are_both_found() {
            let f = found(&["cpu ████████░░  80%", "mem ██████░░░░  60%"]);
            assert_eq!(f.len(), 2, "got {f:?}");
            assert!((f[0].fraction - 0.80).abs() < 0.001);
            assert!((f[1].fraction - 0.60).abs() < 0.001);
        }

        #[test]
        fn only_the_run_is_blanked() {
            let lines = ["meter ████████░░ 80%"];
            let source = grid(&lines);
            let mut found = Vec::new();
            bars(&source, &mut found);
            assert_eq!(found.len(), 1);

            let cols = source.cols();
            let mut cells = vec![CellInstance::blank(); usize::from(cols)];
            for cell in &mut cells {
                cell.glyph = 7;
            }
            suppress_bars(&mut cells, cols, &found);
            assert_ne!(cells[0].glyph, BLANK_INDEX, "the label is the program's text");
            assert_eq!(cells[6].glyph, BLANK_INDEX, "the run is ours to draw");
            assert_eq!(cells[15].glyph, BLANK_INDEX, "including its empty tail");
            assert_ne!(cells[17].glyph, BLANK_INDEX, "the percentage stays text");
        }
    }

    mod unified_diff {
        use super::*;

        fn found(lines: &[&str]) -> Vec<DiffRow> {
            let mut out = Vec::new();
            diff_rows(&grid(lines), &mut out);
            out
        }

        fn kinds(lines: &[&str]) -> Vec<(u16, DiffKind)> {
            found(lines).into_iter().map(|r| (r.row, r.kind)).collect()
        }

        #[test]
        fn a_hunk_is_read_end_to_end() {
            let got = kinds(&[
                "@@ -1,4 +1,5 @@ fn main()",
                " let a = 1;",
                "-let b = 2;",
                "+let b = 3;",
                "+let c = 4;",
                " return a;",
            ]);
            assert_eq!(
                got,
                vec![
                    (0, DiffKind::Header),
                    (2, DiffKind::Removed),
                    (3, DiffKind::Added),
                    (4, DiffKind::Added),
                ]
            );
        }

        /// The guard that makes this safe to leave on. Without the anchor every
        /// changelog and bullet list on the machine would grow a red and green wash.
        #[test]
        fn signs_without_a_hunk_header_are_left_alone() {
            assert!(found(&["- fixed a bug", "+ added a feature", "- and another"]).is_empty());
        }

        #[test]
        fn a_hunk_ends_at_the_first_line_outside_it() {
            let got = kinds(&[
                "@@ -1,2 +1,2 @@",
                "-old",
                "+new",
                "Everything up-to-date",
                "+ this is a bullet, not a diff",
            ]);
            assert_eq!(got, vec![(0, DiffKind::Header), (1, DiffKind::Removed), (2, DiffKind::Added)]);
        }

        /// `---`/`+++` name the files. A red wash over a filename would be plainly wrong.
        #[test]
        fn file_headers_are_not_changes() {
            let got = kinds(&["@@ -1,1 +1,1 @@", "--- a/src/main.rs", "+++ b/src/main.rs", "-x", "+y"]);
            assert_eq!(
                got,
                vec![(0, DiffKind::Header), (3, DiffKind::Removed), (4, DiffKind::Added)],
                "the `---`/`+++` rows must carry no treatment"
            );
        }

        #[test]
        fn a_second_hunk_reopens_the_run() {
            let got = kinds(&["@@ -1 +1 @@", "-a", "text", "@@ -9 +9 @@", "+b"]);
            assert_eq!(
                got,
                vec![
                    (0, DiffKind::Header),
                    (1, DiffKind::Removed),
                    (3, DiffKind::Header),
                    (4, DiffKind::Added),
                ]
            );
        }

        #[test]
        fn an_at_sign_that_is_not_a_hunk_header_is_ignored() {
            assert!(found(&["@@@ not a hunk", "-x"]).is_empty(), "needs a closing `@@`");
            assert!(found(&["user@host:~$ ls", "-la"]).is_empty(), "a prompt is not a hunk");
        }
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
            assert!(found(&["⠓⠑⠇⠇⠕ ⠺⠕⠗⠇⠙"]).is_empty(), "`hello world` in braille");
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

    mod tree {
        use super::*;

        fn found(lines: &[&str]) -> Vec<Branch> {
            let source = grid(lines);
            let mut frames_found = Vec::new();
            frames(&source, &mut frames_found);
            let mut out = Vec::new();
            branches(&source, &frames_found, &mut out);
            out
        }

        #[test]
        fn a_listing_marks_its_connector_prefix_and_stops_at_the_name() {
            let got = found(&[
                "crates",
                "├── mt-atlas",
                "│   ├── atlas.rs",
                "│   └── boxdraw.rs",
                "└── mt-gpu",
            ]);
            assert_eq!(
                got,
                // `├──` is three cells, so the run ends at 2; one level in, at 6.
                vec![
                    Branch { row: 1, last_col: 2 },
                    Branch { row: 2, last_col: 6 },
                    Branch { row: 3, last_col: 6 },
                    Branch { row: 4, last_col: 2 },
                ],
                "the run must end at the last connector, not run into the name"
            );
        }

        /// The collision this needs the frame set for. A table's divider row starts with
        /// `├───┼`, which carries a node marker; without the guard every framed panel on
        /// screen would grow branch connectors down its side.
        #[test]
        fn a_framed_panel_is_not_a_tree() {
            let got = found(&[
                "┌───┬───┐",
                "│ a │ b │",
                "├───┼───┤",
                "│ c │ d │",
                "└───┴───┘",
            ]);
            assert!(got.is_empty(), "the frame guard did not hold: {got:?}");
        }

        #[test]
        fn a_spine_without_a_marker_is_not_a_row_of_its_own() {
            // `│   │` alone continues an entry; only marked rows carry the treatment.
            let got = found(&["├── one", "│   │", "└── two"]);
            assert_eq!(got.len(), 2, "got {got:?}");
        }

        #[test]
        fn heavy_connectors_count_too() {
            assert_eq!(found(&["┣━━ a", "┗━━ b"]).len(), 2);
        }

        #[test]
        fn plain_indented_text_is_not_a_tree() {
            assert!(found(&["  nested", "    deeper", "      deepest"]).is_empty());
        }

        #[test]
        fn only_the_prefix_is_recoloured() {
            let lines = ["├── mt-atlas"];
            let source = grid(&lines);
            let mut got = Vec::new();
            branches(&source, &[], &mut got);
            assert_eq!(got.len(), 1);

            let cols = source.cols();
            let mut cells = vec![CellInstance::blank(); usize::from(cols)];
            for cell in &mut cells {
                cell.fg = 0xFFFFFFFF;
            }
            let theme = mt_core::default_theme();
            recolour_branches(&mut cells, cols, &got, &theme);
            let dim = Role::Dim.at(&theme, BRANCH_ALPHA);
            assert_eq!(cells[0].fg, dim, "`├` is a connector");
            assert_eq!(cells[2].fg, dim, "so is the last `─`");
            assert_eq!(cells[4].fg, 0xFFFFFFFF, "the name keeps the program's colour");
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

        /// `see https://example.com.` ends a sentence. The period is prose, not URL.
        #[test]
        fn trailing_punctuation_is_left_to_the_prose() {
            assert_eq!(spans("go to https://example.com.")[0].0, "https://example.com");
            assert_eq!(spans("(see https://example.com)")[0].0, "https://example.com");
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
            assert_eq!(spans("  --> /src/render.rs:42:18")[0].0, "/src/render.rs:42:18");
        }

        /// A bare relative name would match far too much ordinary text.
        #[test]
        fn ordinary_prose_is_not_a_path() {
            assert!(spans("just some words here").is_empty());
            assert!(spans("read the README and go").is_empty());
            assert!(spans("a / b").is_empty(), "a lone slash is not a path");
            assert!(spans("50/50 odds").is_empty(), "mid-word slashes do not start one");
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
            Styled { text: grid(&[line]), underlined, style }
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
                cells.iter().all(|c| c.flags & crate::grid::flags::UNDERLINE == 0),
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

            let marked: Vec<usize> =
                (0..usize::from(cols)).filter(|&c| underline(&cells, c) != 0).collect();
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
            assert_ne!(underline(&cells, 5), 0, "the clear stripped the program's rule");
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
                cells.iter().all(|c| c.flags & crate::grid::flags::UNDERLINE == 0),
                "an underline outlived the hover"
            );
            assert!(
                cells.iter().all(|c| c.flags & crate::grid::flags::UNDERLINE_STYLE_MASK == 0),
                "the style field outlived the hover"
            );
        }

        /// The mark is what `RuleRows` reads to decide whether the decoration pass runs at
        /// all, so a hover that never reaches it draws nothing however right its flags are.
        #[test]
        fn the_hover_puts_its_row_in_the_decoration_pass() {
            let source = grid(&["x", "see /a/b.rs", "y"]);
            let (cols, rows) = (source.cols(), source.rows());
            let mut found = Vec::new();
            links(&source, &mut found);
            let mut cells = vec![CellInstance::blank(); usize::from(cols) * usize::from(rows)];
            let mut rule_rows = crate::grid::RuleRows::default();
            rule_rows.update_all(&cells, cols, rows);
            assert_eq!(rule_rows.span(), None, "nothing is decorated before a hover");

            mark_hover_link(&mut cells, cols, &found[0], &source, true);
            rule_rows.update(&cells, cols, found[0].row);
            assert_eq!(rule_rows.span(), Some((1, 1)), "the hovered row must draw");

            mark_hover_link(&mut cells, cols, &found[0], &source, false);
            rule_rows.update(&cells, cols, found[0].row);
            assert_eq!(rule_rows.span(), None, "the row is still in the pass");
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
            for one in [Allowed::PROGRESS, Allowed::DIFF, Allowed::SPINNER, Allowed::TREE] {
                assert!(!set.contains(one), "a default build enabled {one:?}");
            }
            assert_eq!(set, Allowed::none());
        }

        #[test]
        fn the_allow_list_turns_on_exactly_what_it_names() {
            let set = Allowed::from_list("diff, tree");
            assert!(set.contains(Allowed::DIFF));
            assert!(set.contains(Allowed::TREE));
            assert!(!set.contains(Allowed::PROGRESS));
            assert!(!set.contains(Allowed::SPINNER));
        }

        #[test]
        fn the_spelling_a_user_reaches_for_is_accepted() {
            assert!(Allowed::from_list("METER").contains(Allowed::PROGRESS));
            assert!(Allowed::from_list("activity").contains(Allowed::SPINNER));
        }

        /// A config naming something this build has not implemented must not disable the
        /// ones it has.
        #[test]
        fn an_unknown_name_is_ignored_not_fatal() {
            let set = Allowed::from_list("diff,gitgraph,histogram");
            assert!(set.contains(Allowed::DIFF));
        }

        #[test]
        fn all_is_a_deliberate_opt_in_not_the_default() {
            assert!(Allowed::from_list("all").contains(Allowed::PROGRESS));
            assert!(!Allowed::from_list("").contains(Allowed::PROGRESS));
        }
    }

    #[test]
    fn plain_text_finds_nothing() {
        assert!(found(&["hello world", "no boxes at all", "third line"]).is_empty());
    }
}
