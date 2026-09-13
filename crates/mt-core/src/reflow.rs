//! Rewrapping a stream of rows at a new column count.
//!
//! Kept free of `Screen` on purpose. The cases that matter — a wide pair landing on the
//! boundary, a round trip through a narrower width, a point in the middle of a continued
//! line — are properties of the rewrap itself, and testing them through a screen would
//! only add ways to be wrong.

use crate::screen::{
    Cell, ClusterId, LinkId, Marks, NO_CLUSTER, NO_LINK, NO_MARKS, ext_flags, flags,
};

/// One row going in.
///
/// Borrowed: the caller owns either a live grid or a history line, and neither wants to
/// be cloned to be read.
pub(crate) struct SourceRow<'a> {
    pub cells: &'a [Cell],
    pub marks: Option<&'a [Marks]>,
    /// OSC 8 hyperlink ids, indexed like `cells`.
    pub links: Option<&'a [LinkId]>,
    /// Grapheme cluster ids, indexed like `cells`.
    pub clusters: Option<&'a [ClusterId]>,
    /// SGR 58 underline colours, indexed like `cells`.
    pub ul_colours: Option<&'a [u32]>,
    /// This row's logical line continues on the next.
    pub wrapped: bool,
}

/// One row coming out, already `new_cols` wide.
pub(crate) struct OutRow {
    pub cells: Vec<Cell>,
    pub marks: Option<Vec<Marks>>,
    pub links: Option<Vec<LinkId>>,
    pub clusters: Option<Vec<ClusterId>>,
    pub ul_colours: Option<Vec<u32>>,
    pub wrapped: bool,
    /// Where each cell of this row sat before the rewrap, as an index into the input
    /// rows and a column, packed. [`NO_SOURCE`] for a column nothing landed in.
    ///
    /// The rewrap is the only thing that ever knows this, and the settle is
    /// the only consumer — so it is recorded here rather than reconstructed later from
    /// an inverted [`ReflowMap`], which would cost a search per cell.
    pub from: Vec<u32>,
}

/// A cell that came from nowhere: a column the rewrap left blank.
pub const NO_SOURCE: u32 = u32::MAX;

/// Packs an input row index and column into one `u32`.
#[inline]
pub(crate) const fn pack_source(row: usize, col: usize) -> u32 {
    ((row as u32) << 16) | (col as u32 & 0xFFFF)
}

/// The input row index a [`NO_SOURCE`]-free entry came from.
#[inline]
pub const fn source_row(packed: u32) -> u16 {
    (packed >> 16) as u16
}

/// The input column a [`NO_SOURCE`]-free entry came from.
#[inline]
pub const fn source_col(packed: u32) -> u16 {
    (packed & 0xFFFF) as u16
}

/// Where every old display position went.
///
/// The rewrap computes this anyway, and three separate consumers need
/// it — the absolute-line remap, the viewport anchor, and eventually the
/// settle. So it is returned rather than thrown away.
pub struct ReflowMap {
    base_old: u64,
    base_new: u64,
    new_cols: u16,
    /// For each old row, where its column 0 landed: (new row offset, new column).
    starts: Vec<(u32, u16)>,
    /// Where a row's walk restarts partway through it: (old row, old column, new row
    /// offset, new column), in increasing order.
    ///
    /// A row's own anchor only describes the columns that sit a fixed distance from it,
    /// and a wide character breaks that: a pair too wide for the rest of the row leaves
    /// a column empty, and one too wide for *any* row at the new width takes two source
    /// columns and no output column at all. Either way the columns after it need an
    /// anchor of their own. Empty for a row of narrow cells, which is nearly all of them.
    breaks: Vec<(u32, u16, u32, u16)>,
}

impl ReflowMap {
    /// Where old `(line, col)` is now.
    ///
    /// A line outside the rewrapped span answers with itself. That is what makes a
    /// bounded pass work: the history above the window was not touched, so its lines
    /// keep their numbers.
    ///
    /// Every column the rewrap actually emitted answers with where it put it: an anchor
    /// is recorded at each row's start and again wherever a wide character restarted the
    /// walk mid-row, so the shift a wide pair causes cannot accumulate across a row.
    ///
    /// What stays approximate is a column that was never emitted — one past the trailing
    /// blanks the row was trimmed to, or the inside of a pair that could not fit the new
    /// width — which extrapolates from the nearest anchor and can land a column or two
    /// off. That is cosmetic, the consumers being a prompt's start column and an object's
    /// anchor, and closing it would mean storing a position per cell rather than per
    /// anchor.
    #[must_use]
    pub fn point(&self, line: u64, col: u16) -> (u64, u16) {
        let Some(index) = line.checked_sub(self.base_old) else {
            return (line, col);
        };
        let Some(&(mut row, mut anchor_col)) = self.starts.get(index as usize) else {
            return (line, col);
        };
        // The row's own anchor governs, unless a mid-row break sits at or before `col`.
        // Breaks are pushed in increasing (row, column) order, so the last one at or
        // before the query is the one that covers it — and it has to belong to *this*
        // row, or a row without breaks would borrow an earlier row's.
        let mut anchored_at = 0;
        let key = (index as u32, col);
        let at = self.breaks.partition_point(|&(r, c, _, _)| (r, c) <= key);
        if let Some(&(r, c, new_row, new_col)) = at.checked_sub(1).and_then(|i| self.breaks.get(i))
            && r == key.0
        {
            (anchored_at, row, anchor_col) = (c, new_row, new_col);
        }
        let cols = u32::from(self.new_cols.max(1));
        let offset = u32::from(anchor_col) + u32::from(col.saturating_sub(anchored_at));
        (
            self.base_new + u64::from(row) + u64::from(offset / cols),
            (offset % cols) as u16,
        )
    }

    /// How many old rows this map covers.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.starts.len()
    }
}

/// Rewraps `rows` to `new_cols`, preserving logical lines.
///
/// `base_old` / `base_new` are the absolute display line each sequence starts at, so the
/// returned map speaks the caller's coordinates rather than its own.
///
/// `cursor` is `(row index into `rows`, column)` when the cursor stands on one of them.
/// It is here for one reason, and it is not cosmetic: **the trailing blanks a line is
/// trimmed of are content when the cursor is standing past them.** A prompt of 71
/// characters and a space is 72 columns with the cursor at 72; trim the space and the
/// line is exactly 71 wide, fits the narrowed row with no wrap flag, and the two halves
/// are no longer one logical line — so widening the window back never rejoins them and
/// the caret is left a row below its prompt for good. Measured against four engines
/// (`oracle-divergences.md`, B7): rio, alacritty and qwertty all bring the caret back.
pub(crate) fn rewrap(
    rows: &[SourceRow<'_>],
    new_cols: u16,
    base_old: u64,
    base_new: u64,
    cursor: Option<(usize, u16)>,
) -> (Vec<OutRow>, ReflowMap) {
    let new_cols = new_cols.max(1);
    let width = usize::from(new_cols);
    let mut out: Vec<OutRow> = Vec::new();
    let mut starts: Vec<(u32, u16)> = Vec::with_capacity(rows.len());
    // Stays empty unless a wide character actually breaks a row's walk, so narrow
    // content pays one unallocated `Vec` for this.
    let mut breaks: Vec<(u32, u16, u32, u16)> = Vec::new();

    let default_fg = rows
        .iter()
        .find_map(|row| row.cells.first().map(|cell| cell.fg()))
        .unwrap_or(0xffff_ffff);
    let any_marks = rows.iter().any(|row| row.marks.is_some());
    // Same lazy rule as the marks: a rewrap of link-free content allocates no id array.
    let any_links = rows.iter().any(|row| row.links.is_some());
    // And the same rule a third time: a rewrap of cluster-free content — every ordinary
    // session — allocates no id array at all.
    let any_clusters = rows.iter().any(|row| row.clusters.is_some());
    // And a fourth time: a rewrap of content with no `SGR 58` in it — every ordinary session
    // — allocates no colour array at all.
    let any_ul_colours = rows.iter().any(|row| row.ul_colours.is_some());

    // Cursor into the row currently being filled. Set when the first row is opened.
    let mut col: usize;

    let mut index = 0;
    while index < rows.len() {
        // Collect one logical line: this row plus every row it continues into.
        let start = index;
        while rows[index].wrapped && index + 1 < rows.len() {
            index += 1;
        }
        let end = index;
        index += 1;

        // Trailing blanks come off the last physical row only. A continued row is full
        // by definition, and trimming it would drop spaces a program meant to keep.
        // `WIDE_TRAIL` counts as content for the same reason it does in `occupies_row`:
        // trimming a pair's second column hands the walk below a lead with no trail.
        //
        // **A blank that carries a combining mark is not a blank tail — `R3f-04`.** The
        // rule is `R3e-01`'s, measured against rio and wezterm: both read `"X \u{301}"`
        // out of scrollback where we read `"X"`. It was fixed there at `content_len`, and
        // this reader trimmed the column before `trim_trailing` was ever reached, so the
        // marks the reflow push hands over described a column that no longer existed.
        //
        // **Ink on a blank counts, and the cursor does not — `R3g-01`, and the four flags
        // were decided separately.** `R3g` added the mark dimension here and filed the
        // attribute one, because `occupies_row` counts
        // `OVERLINE | UNDERLINE | STRIKE | CURSOR_CELL | WIDE_TRAIL` where this reader
        // counted `WIDE_TRAIL` alone, so an underlined trailing space was content on the
        // scroll into history and dropped on the resize. `R3h` measured it: through a
        // shrink-and-grow both witnesses keep the underline and the strike on that column
        // and we alone lose them, and wezterm keeps the overline (rio has no overline bit
        // — `attrs/mod.rs:44-47`). The three ink flags are added; **`CURSOR_CELL` is not.**
        // It is not a pen attribute — `screen.rs:255`, it "belongs to the cursor's position
        // rather than the pen" — a row on its way into history has no cursor on it, and the
        // cursor's real claim on a trailing blank is already held below, by `cursor`, which
        // is the mechanism shaped for it.
        //
        // **`content_len` is still deliberately not called**, and the set below is not
        // `occupies_row`'s: sharing that function would put `CURSOR_CELL` in and would make
        // the *live grid's* content boundary this reader's business, which is `R2x-02`'s
        // subject and what `R3e-01` kept `occupies_row` narrow to avoid. Nor do the
        // witnesses' own rule get copied: they keep *italic* and *hidden* on that column
        // too, which is not a content judgement but the absence of a trimming rule, and a
        // history that trims nothing is the 40 MB of spaces `trim_trailing` exists to
        // refuse.
        const INK_ON_A_BLANK: u16 =
            flags::OVERLINE | flags::UNDERLINE | flags::STRIKE | flags::WIDE_TRAIL;
        let last = &rows[end];
        let by_cell = last
            .cells
            .iter()
            .rposition(|cell| {
                cell.ch() != ' ' || cell.bg() != 0 || cell.flags() & INK_ON_A_BLANK != 0
            })
            .map_or(0, |i| i + 1);
        // Bounded by `cells` for the same reason `content_len` is, and the shape is routine
        // rather than hypothetical: a history line comes back in trimmed of its blank tail
        // with its marks array still the full width it was written at, so the two slices
        // differ in length on every rewrap that follows a rewrap. **No test can tell the
        // bound from its absence today** — removing it reddens nothing, because both history
        // writers go through `content_len`, which keeps every non-empty mark inside the cells
        // it kept. It states which slice governs when that invariant is the thing that
        // breaks: a mark with no column is not content, and `last_len` indexes `cells`.
        let by_mark = last.marks.map_or(0, |marks| {
            marks[..marks.len().min(last.cells.len())]
                .iter()
                .rposition(|m| *m != NO_MARKS)
                .map_or(0, |i| i + 1)
        });
        let mut last_len = by_cell.max(by_mark);
        // Nothing behind the cursor is trailing — see the note on `cursor` above. Only the
        // last row is trimmed at all, so only a cursor standing on *it* can hold blanks.
        if let Some((row, col)) = cursor
            && row == end
        {
            last_len = last_len.max(usize::from(col)).min(rows[end].cells.len());
        }

        // Every logical line begins on a fresh row.
        out.push(OutRow {
            cells: vec![Cell::blank(default_fg); width],
            marks: any_marks.then(|| vec![NO_MARKS; width]),
            links: any_links.then(|| vec![NO_LINK; width]),
            clusters: any_clusters.then(|| vec![NO_CLUSTER; width]),
            ul_colours: any_ul_colours.then(|| vec![crate::screen::NO_UL_COLOUR; width]),
            wrapped: false,
            from: vec![NO_SOURCE; width],
        });
        col = 0;

        for (n, source) in rows[start..=end].iter().enumerate() {
            // A **continued** row whose last cell is the blank a deferred wide pair left at
            // the old margin contributes one column less: that blank exists only because the
            // pair did not fit the width the row was written at, and at the new width the
            // question is asked again. `R6-02`, and it is the one conviction Pass 4 returned
            // against us — rio and wezterm both read `"b日 cd"` where we read `"b 日 cd"`
            // at 20→12, 20→9 and 20→6.
            //
            // **Read off a bit rather than inferred from the blank, and that distinction is
            // the whole fix.** `R3j` measured the other half: a genuine space a program
            // printed at that same column is *kept* by all three engines (3-0 at 6/9/12), and
            // after the two writes `Screen`'s state is byte-for-byte identical. A structural
            // rule here — "drop a continued row's trailing blank before a wide lead" — closes
            // the three measured widths and opens three fresh divergences on ordinary mixed
            // Latin/CJK text. So the provenance is marked by the operation that knows it:
            // `term.rs` while printing, or the new-margin branch below during reflow.
            //
            // The spacer is always on a continued row: `print_char` sets `wrap_pending` and
            // flushes it in the same call. `R3g`/`R3h`'s last-row extent (`by_cell.max(by_mark)`
            // above) is untouched, so the four-axes warning does not fire.
            //
            // Cost: one `u8` AND-test per **continued** row, no allocation, nothing per cell.
            let len = if start + n == end {
                last_len
            } else if source
                .cells
                .last()
                .is_some_and(|cell| cell.ext() & ext_flags::WIDE_SPACER != 0)
            {
                source.cells.len() - 1
            } else {
                source.cells.len()
            };
            // Recorded before any of this row is emitted: the entry has to describe
            // where *this* row's column 0 landed, not where the row finished.
            starts.push(((out.len() - 1) as u32, col as u16));

            let mut i = 0;
            while i < len {
                let cell = source.cells[i];
                let wide = cell.flags() & flags::WIDE != 0;
                let need = if wide { 2 } else { 1 };
                if need > width {
                    // need > width only when need == 2, i.e. only for a wide cell (a
                    // narrow cell's need of 1 never exceeds width, which is >= 1).
                    // A wide cell cannot fit any row at this width at all — drop it
                    // (and its trail, if present) rather than writing past the row.
                    // Unreachable through the shipping UI's minimum window size today,
                    // but `new_cols.max(1)` above makes width 1 a contract-valid input.
                    debug_assert!(wide);
                    i += if i + 1 < source.cells.len() { 2 } else { 1 };
                    // Two source columns that cost no output column: what follows no
                    // longer sits a fixed distance from this row's anchor, so it gets
                    // one here — at the column the walk resumes from, where it stands.
                    breaks.push((
                        (start + n) as u32,
                        i as u16,
                        (out.len() - 1) as u32,
                        col as u16,
                    ));
                    continue;
                }
                if col + need > width {
                    // A pair that will not fit the rest of the row vacates a column and
                    // needs an anchor; a plain wrap off the end of a full row wastes
                    // nothing and stays linear from the one the row already has.
                    let vacated = col < width;
                    let row = out.last_mut().expect("a row is always open");
                    row.wrapped = true;
                    if vacated {
                        // This new margin created the same layout-only spacer as the live
                        // print path. Mark it so logical readers omit it without guessing
                        // away a genuine space that the program printed.
                        row.cells[col] = Cell::wide_spacer(default_fg);
                    }
                    out.push(OutRow {
                        cells: vec![Cell::blank(default_fg); width],
                        marks: any_marks.then(|| vec![NO_MARKS; width]),
                        links: any_links.then(|| vec![NO_LINK; width]),
                        clusters: any_clusters.then(|| vec![NO_CLUSTER; width]),
                        ul_colours: any_ul_colours
                            .then(|| vec![crate::screen::NO_UL_COLOUR; width]),
                        wrapped: false,
                        from: vec![NO_SOURCE; width],
                    });
                    col = 0;
                    if vacated {
                        breaks.push(((start + n) as u32, i as u16, (out.len() - 1) as u32, 0));
                    }
                }
                let target = out.last_mut().expect("a row is always open");
                target.cells[col] = cell;
                target.from[col] = pack_source(start + n, i);
                if let (Some(dst), Some(src)) = (target.marks.as_mut(), source.marks) {
                    dst[col] = src.get(i).copied().unwrap_or(NO_MARKS);
                }

                if let (Some(dst), Some(src)) = (target.links.as_mut(), source.links) {
                    dst[col] = src.get(i).copied().unwrap_or(NO_LINK);
                }
                if let (Some(dst), Some(src)) = (target.clusters.as_mut(), source.clusters) {
                    dst[col] = src.get(i).copied().unwrap_or(NO_CLUSTER);
                }
                if let (Some(dst), Some(src)) = (target.ul_colours.as_mut(), source.ul_colours) {
                    dst[col] = src.get(i).copied().unwrap_or(crate::screen::NO_UL_COLOUR);
                }
                col += 1;
                i += 1;
                // The trail rides with its lead, always into the next column.
                if wide && i < source.cells.len() {
                    target.cells[col] = source.cells[i];
                    target.from[col] = pack_source(start + n, i);
                    if let (Some(dst), Some(src)) = (target.marks.as_mut(), source.marks) {
                        dst[col] = src.get(i).copied().unwrap_or(NO_MARKS);
                    }

                    if let (Some(dst), Some(src)) = (target.links.as_mut(), source.links) {
                        dst[col] = src.get(i).copied().unwrap_or(NO_LINK);
                    }
                    if let (Some(dst), Some(src)) = (target.clusters.as_mut(), source.clusters) {
                        dst[col] = src.get(i).copied().unwrap_or(NO_CLUSTER);
                    }
                    if let (Some(dst), Some(src)) = (target.ul_colours.as_mut(), source.ul_colours)
                    {
                        dst[col] = src.get(i).copied().unwrap_or(crate::screen::NO_UL_COLOUR);
                    }
                    col += 1;
                    i += 1;
                }
            }
        }
    }

    // The walk only ever moves forward, so this holds by construction — asserted because
    // `point()` binary-searches it, and an unsorted entry would misplace content quietly
    // rather than fail.
    debug_assert!(breaks.is_sorted_by_key(|&(row, col, _, _)| (row, col)));

    let map = ReflowMap {
        base_old,
        base_new,
        new_cols,
        starts,
        breaks,
    };
    (out, map)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FG: u32 = 0xffff_ffff;

    /// One row of `text`, padded with blanks to `cols`.
    fn row(text: &str, cols: u16) -> Vec<Cell> {
        let mut cells = vec![Cell::blank(FG); usize::from(cols)];
        for (i, ch) in text.chars().take(usize::from(cols)).enumerate() {
            cells[i].set_ch(ch);
            cells[i].set_written(true);
        }
        cells
    }

    fn add_flags(cell: &mut Cell, add: u16) {
        cell.set_flags(cell.flags() | add);
    }

    fn src(cells: &[Cell], wrapped: bool) -> SourceRow<'_> {
        SourceRow {
            cells,
            marks: None,
            links: None,
            clusters: None,
            ul_colours: None,
            wrapped,
        }
    }

    /// **The rewrap's own extent, isolated from everything that composes over it — `R3g-01`.**
    ///
    /// `screen.rs:1441` passes each rewrapped row through `trim_trailing` on the way into
    /// history, so the *stored* length of a history line is the composition of this predicate
    /// with `occupies_row`, and a reader downstream of that composition **cannot see this
    /// predicate widen past `occupies_row` at all**. Measured, not reasoned: adding
    /// `flags::ITALIC` to `INK_ON_A_BLANK` changes no stored history line and no
    /// `GridSource::cell`, so an assertion about italic taken downstream is green either way —
    /// a guard witnessing nothing, which METHOD §5 is about. This reads `from`, which the walk
    /// writes per output cell as it lays the row down, so it reports the extent this function
    /// chose and nothing else.
    #[test]
    fn the_rewraps_extent_counts_ink_on_a_blank_and_not_the_cursor() {
        // Columns of the source row the rewrap actually laid down.
        let emitted = |attrs: u16| -> usize {
            let mut cells = row("a", 10);
            cells[1].set_ch(' ');
            cells[1].set_flags(attrs);
            cells[1].set_written(true);
            let (out, _) = rewrap(&[src(&cells, false)], 10, 0, 0, None);
            out[0]
                .from
                .iter()
                .rposition(|&f| f != NO_SOURCE)
                .map_or(0, |i| i + 1)
        };

        // The instrument's own control: with nothing on the blank the extent is one column,
        // so a `2` below is this predicate answering and not the reader stuck at yes.
        assert_eq!(
            emitted(0),
            1,
            "a bare trailing blank was counted as content"
        );

        for (name, flag) in [
            ("UNDERLINE", flags::UNDERLINE),
            ("STRIKE", flags::STRIKE),
            ("OVERLINE", flags::OVERLINE),
            ("WIDE_TRAIL", flags::WIDE_TRAIL),
        ] {
            assert_eq!(
                emitted(flag),
                2,
                "{name} on a trailing blank was trimmed out of the rewrap's extent — `R3g-01`. \
                 The scroll into history keeps this column (`occupies_row`) and the resize must \
                 not be the path that drops it"
            );
        }

        for (name, flag) in [
            ("CURSOR_CELL", flags::CURSOR_CELL),
            ("ITALIC", flags::ITALIC),
        ] {
            assert_eq!(
                emitted(flag),
                1,
                "{name} widened the rewrap's extent. `CURSOR_CELL` is the one flag of \
                 `occupies_row`'s that this predicate deliberately refuses — it belongs to the \
                 cursor's position rather than the pen (`screen.rs:255`), and `rewrap`'s own \
                 `cursor` parameter already holds the blanks a live caret stands past. `ITALIC` \
                 is the other side: both witnesses keep it on that column, and they keep it \
                 because they trim nothing, which is not a rule to copy"
            );
        }
    }

    /// Where the rewrap actually put source `(row, col)`, read back from `from`.
    ///
    /// The ground truth [`ReflowMap::point`] is approximating: `from` is written per
    /// output cell as the rewrap lays it down, so it cannot drift the way an anchor can.
    fn landed_at(out: &[OutRow], row: usize, col: usize) -> (u64, u16) {
        let want = pack_source(row, col);
        out.iter()
            .enumerate()
            .find_map(|(r, o)| {
                o.from
                    .iter()
                    .position(|&f| f == want)
                    .map(|c| (r as u64, c as u16))
            })
            .expect("the cell was emitted somewhere")
    }

    fn text_of(out: &OutRow) -> String {
        out.cells
            .iter()
            .map(|c| c.ch())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn a_wrapped_pair_rejoins_and_splits_at_the_new_width() {
        let a = row("abcde", 5);
        let b = row("fgh", 5);
        let (out, _) = rewrap(&[src(&a, true), src(&b, false)], 4, 0, 0, None);
        assert_eq!(out.len(), 2);
        assert_eq!(text_of(&out[0]), "abcd");
        assert_eq!(text_of(&out[1]), "efgh");
        assert!(out[0].wrapped);
        assert!(!out[1].wrapped, "the last row of a logical line ends it");
    }

    #[test]
    fn an_explicit_break_is_never_joined() {
        let a = row("abcde", 5);
        let b = row("fgh", 5);
        // Same two rows, but `a` ended its logical line.
        let (out, _) = rewrap(&[src(&a, false), src(&b, false)], 10, 0, 0, None);
        assert_eq!(out.len(), 2, "widening must not merge two separate lines");
        assert_eq!(text_of(&out[0]), "abcde");
        assert_eq!(text_of(&out[1]), "fgh");
    }

    #[test]
    fn narrowing_then_widening_restores_the_original() {
        let a = row("abcdefghij", 10);
        let narrowed = rewrap(&[src(&a, false)], 3, 0, 0, None).0;
        let cells: Vec<Vec<Cell>> = narrowed.iter().map(|r| r.cells.clone()).collect();
        let again: Vec<SourceRow<'_>> = cells
            .iter()
            .zip(&narrowed)
            .map(|(cells, r)| src(cells, r.wrapped))
            .collect();
        let (out, _) = rewrap(&again, 10, 0, 0, None);
        assert_eq!(out.len(), 1);
        assert_eq!(text_of(&out[0]), "abcdefghij");
    }

    #[test]
    fn a_wide_pair_moves_down_rather_than_splitting() {
        let mut cells = row("abc", 4);
        // A double-width character occupying the last two columns of a 4-wide row.
        cells[2].set_ch('漢');
        add_flags(&mut cells[2], flags::WIDE);
        cells[3].set_ch(' ');
        add_flags(&mut cells[3], flags::WIDE_TRAIL);
        let (out, _) = rewrap(&[src(&cells, false)], 3, 0, 0, None);
        assert_eq!(out.len(), 2, "the pair could not fit beside 'ab'");
        assert_eq!(out[0].cells[2].ch(), ' ', "column vacated for the pair");
        assert_eq!(out[0].cells[2].flags() & flags::WIDE, 0);
        assert_eq!(
            out[0].cells[2].ext() & ext_flags::WIDE_SPACER,
            ext_flags::WIDE_SPACER,
            "resize-created spacer lost the provenance logical readers need"
        );
        assert_eq!(out[1].cells[0].ch(), '漢');
        assert_eq!(
            out[1].cells[1].flags() & flags::WIDE_TRAIL,
            flags::WIDE_TRAIL
        );
    }

    #[test]
    fn combining_marks_travel_with_their_base_cell() {
        let cells = row("abcde", 5);
        let mut marks = vec![NO_MARKS; 5];
        marks[4][0] = '\u{0301}';
        let rows = [SourceRow {
            cells: &cells,
            marks: Some(&marks),
            links: None,
            clusters: None,
            ul_colours: None,
            wrapped: false,
        }];
        let (out, _) = rewrap(&rows, 3, 0, 0, None);
        assert_eq!(text_of(&out[1]), "de");
        assert_eq!(out[1].marks.as_ref().unwrap()[1][0], '\u{0301}');
    }

    /// A hyperlink split across a narrower window is still one link on both halves.
    ///
    /// The id rides the cell, exactly as a mark does, so a rewrap that puts "cd" on the
    /// first row and "e" on the second must leave every one of those cells pointing at
    /// the same entry. Storing spans per row instead is what would need recomputing here.
    #[test]
    fn a_hyperlink_travels_with_its_cells_through_a_rewrap() {
        let cells = row("abcde", 5);
        // "cde" is the link; "ab" is plain text beside it.
        let links = vec![NO_LINK, NO_LINK, 7, 7, 7];
        let rows = [SourceRow {
            cells: &cells,
            marks: None,
            links: Some(&links),
            clusters: None,
            ul_colours: None,
            wrapped: false,
        }];
        let (out, _) = rewrap(&rows, 3, 0, 0, None);
        assert_eq!(text_of(&out[0]), "abc");
        assert_eq!(text_of(&out[1]), "de");
        assert_eq!(
            out[0].links.as_ref().unwrap()[..3],
            [NO_LINK, NO_LINK, 7],
            "the link's first cell stayed on the first row"
        );
        assert_eq!(
            out[1].links.as_ref().unwrap()[..2],
            [7, 7],
            "and the rest of it followed onto the second"
        );
    }

    /// The lazy half of the same rule: link-free content allocates no id array at all.
    #[test]
    fn a_rewrap_with_no_links_allocates_no_ids() {
        let cells = row("abcde", 5);
        let rows = [SourceRow {
            cells: &cells,
            marks: None,
            links: None,
            clusters: None,
            ul_colours: None,
            wrapped: false,
        }];
        let (out, _) = rewrap(&rows, 3, 0, 0, None);
        assert!(out.iter().all(|row| row.links.is_none()));
    }

    #[test]
    fn the_map_follows_a_point_into_the_middle_of_a_rewrapped_line() {
        let a = row("abcde", 5);
        let b = row("fgh", 5);
        let (_, map) = rewrap(&[src(&a, true), src(&b, false)], 4, 0, 0, None);
        // 'a' is old (0,0) → new (0,0).
        assert_eq!(map.point(0, 0), (0, 0));
        // 'e' is old (0,4) → new (1,0).
        assert_eq!(map.point(0, 4), (1, 0));
        // 'f' is old (1,0) → new (1,1).
        assert_eq!(map.point(1, 0), (1, 1));
    }

    #[test]
    fn the_map_offsets_both_ends_by_their_base() {
        let a = row("abcde", 5);
        let (_, map) = rewrap(&[src(&a, false)], 5, 700, 40, None);
        assert_eq!(map.point(700, 2), (40, 2));
    }

    #[test]
    fn a_line_below_the_span_answers_with_itself() {
        // What a bounded pass relies on: the untouched history above the window keeps
        // its own numbers.
        let a = row("abcde", 5);
        let (_, map) = rewrap(&[src(&a, false)], 5, 700, 700, None);
        assert_eq!(map.point(12, 3), (12, 3));
    }

    #[test]
    fn a_blank_buffer_rewraps_to_nothing() {
        let (out, map) = rewrap(&[], 10, 0, 0, None);
        assert!(out.is_empty());
        assert_eq!(map.rows(), 0);
        assert_eq!(
            map.point(0, 0),
            (0, 0),
            "an unmapped line answers, it does not panic"
        );
    }

    #[test]
    fn rewrap_to_one_column_does_not_panic_on_a_wide_cell() {
        let wide_cell = Cell::new('\u{4e2d}', 0xff, 0, flags::WIDE, 0, false, true); // 中
        let trail = Cell::new(' ', 0xff, 0, flags::WIDE_TRAIL, 0, false, false);
        let row = SourceRow {
            cells: &[wide_cell, trail],
            marks: None,
            links: None,
            clusters: None,
            ul_colours: None,
            wrapped: false,
        };
        // Must not panic; a wide cell that cannot fit a 1-column row is dropped/blanked,
        // not written out of bounds.
        let (out, _map) = rewrap(&[row], 1, 0, 0, None);
        assert_eq!(out.len(), 1, "no extra blank row from the guard");
        assert_eq!(out[0].cells.len(), 1);
        assert_eq!(
            out[0].cells[0].ch(),
            ' ',
            "the unfittable pair was dropped, not written"
        );
        assert_eq!(
            out[0].from[0], NO_SOURCE,
            "the dropped pair leaves no source mapping"
        );
    }

    #[test]
    fn a_dropped_wide_pair_does_not_shift_its_neighbours_at_one_column() {
        // The Global Constraints worry: does dropping a mid-row wide pair silently
        // misplace the cells around it? Assert exact positions, not just "no panic".
        let mut cells = row("a", 4);
        cells[1].set_ch('漢');
        add_flags(&mut cells[1], flags::WIDE);
        add_flags(&mut cells[2], flags::WIDE_TRAIL);
        cells[3].set_ch('b');
        let (out, map) = rewrap(&[src(&cells, false)], 1, 0, 0, None);
        assert_eq!(out.len(), 2, "'a' and 'b' survive, one per row");
        assert_eq!(out[0].cells[0].ch(), 'a');
        assert_eq!(out[1].cells[0].ch(), 'b');
        assert_eq!(out[0].from[0], pack_source(0, 0));
        assert_eq!(out[1].from[0], pack_source(0, 3));
        assert!(
            out[0].wrapped,
            "the dropped pair still ends the row, same as an overflow"
        );
        // The map has to agree with `from`: the drop is two source columns that cost no
        // output column, and the old formula answered (3, 0) for a two-row rewrap.
        assert_eq!(map.point(0, 3), landed_at(&out, 0, 3));
        assert_eq!(map.point(0, 3), (1, 0));
    }

    #[test]
    fn point_stays_correct_across_two_wide_pair_wastes_in_one_row() {
        // Two wide pairs placed so each straddles a wrap boundary at width 3: the first
        // vacates column 2 of the first output row, the second vacates column 2 of the
        // next. Both sit before the queried columns, so one anchor per source row
        // under-counts twice and the error leaves the documented ±1 behind.
        let mut cells = row("ab中 文 de", 8);
        add_flags(&mut cells[2], flags::WIDE);
        add_flags(&mut cells[3], flags::WIDE_TRAIL);
        add_flags(&mut cells[4], flags::WIDE);
        add_flags(&mut cells[5], flags::WIDE_TRAIL);
        let (out, map) = rewrap(&[src(&cells, false)], 3, 0, 0, None);
        assert_eq!(out.len(), 4);
        assert_eq!(text_of(&out[0]), "ab", "the pair could not fit beside 'ab'");

        // 'd' sits past both wastes: the old formula answered (2, 0), two columns short.
        assert_eq!(map.point(0, 6), landed_at(&out, 0, 6));
        assert_eq!(map.point(0, 6), (2, 2));
        // 'e' compounds past the row's end: the old formula answered (2, 1) — not a
        // column off, a *row* off.
        assert_eq!(map.point(0, 7), landed_at(&out, 0, 7));
        assert_eq!(map.point(0, 7), (3, 0));
        // A line past the mapped span still answers with itself, waste anchors or not.
        assert_eq!(map.point(9, 1), (9, 1));
    }

    #[test]
    fn one_wide_pair_per_row_tightens_without_moving_its_neighbours() {
        // The regression guard for the fix itself: the single-waste case is where the
        // ±1 was documented, so nothing before the waste may move and the column after
        // it may only get *closer* to where the cell actually landed.
        let mut cells = row("ab中 c", 5);
        add_flags(&mut cells[2], flags::WIDE);
        add_flags(&mut cells[3], flags::WIDE_TRAIL);
        let (out, map) = rewrap(&[src(&cells, false)], 3, 0, 0, None);
        // Before the waste: identical to the old linear answer, to the column.
        assert_eq!(map.point(0, 0), (0, 0));
        assert_eq!(map.point(0, 1), (0, 1));
        assert_eq!(
            map.point(0, 2),
            landed_at(&out, 0, 2),
            "the pair's own lead"
        );
        // After it: the old formula answered (1, 1), the cosmetic ±1. The anchor taken
        // at the waste makes it exact — the bound tightened rather than moving.
        assert_eq!(map.point(0, 4), landed_at(&out, 0, 4));
        assert_eq!(map.point(0, 4), (1, 2));
    }

    #[test]
    fn a_waste_anchor_does_not_leak_into_the_next_source_row() {
        // The way this fix could misplace content: a mid-row anchor answering for a row
        // that never had one. Row 1 is its own logical line and must use its own start.
        let mut cells = row("ab中 c", 5);
        add_flags(&mut cells[2], flags::WIDE);
        add_flags(&mut cells[3], flags::WIDE_TRAIL);
        let next = row("xyz", 3);
        let (out, map) = rewrap(&[src(&cells, false), src(&next, false)], 3, 0, 0, None);
        assert_eq!(map.point(1, 2), landed_at(&out, 1, 2));
        assert_eq!(map.point(1, 2), (2, 2));
    }

    #[test]
    fn a_break_at_a_continued_rows_first_column_beats_that_rows_own_anchor() {
        // The one path where a break *shadows* a row's own anchor instead of refining a
        // later part of it: a continued row whose very first cell is a wide pair with no
        // room beside the previous row's tail. Reachable at every width >= 2, unlike the
        // width-1 drop, which makes it the most production-likely case of the lot.
        let head = row("abc", 3);
        let mut tail = row("中 x", 3);
        add_flags(&mut tail[0], flags::WIDE);
        add_flags(&mut tail[1], flags::WIDE_TRAIL);
        let (out, map) = rewrap(&[src(&head, true), src(&tail, false)], 4, 0, 0, None);
        assert_eq!(out.len(), 2);
        assert_eq!(
            text_of(&out[0]),
            "abc",
            "the pair could not fit beside 'abc'"
        );

        // Row 1's own anchor is (row 0, column 3) — where its walk resumed — so the old
        // formula put its column 0 at (0, 3): the very column the pair vacated.
        assert_eq!(map.point(1, 0), landed_at(&out, 1, 0));
        assert_eq!(map.point(1, 0), (1, 0));
        // And 'x' past the pair, where the old formula answered (1, 1).
        assert_eq!(map.point(1, 2), landed_at(&out, 1, 2));
        assert_eq!(map.point(1, 2), (1, 2));
    }

    #[test]
    fn a_dropped_wide_pair_does_not_drag_the_map_off_its_row() {
        // The width-1 guard drops a pair that fits no row at all: it consumes two source
        // columns and no output column, so a walk from the row's own anchor over-counts
        // by two. Here the drop is at column 0, so no wrap follows to absorb it.
        let mut cells = row("漢 b", 3);
        add_flags(&mut cells[0], flags::WIDE);
        add_flags(&mut cells[1], flags::WIDE_TRAIL);
        let (out, map) = rewrap(&[src(&cells, false)], 1, 0, 0, None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].cells[0].ch(), 'b');
        // The old formula answered (2, 0): two rows below the one row that exists.
        assert_eq!(map.point(0, 2), landed_at(&out, 0, 2));
        assert_eq!(map.point(0, 2), (0, 0));
    }

    #[test]
    fn a_wide_pair_exactly_fills_a_two_column_row() {
        // The narrowest width a wide pair *can* still occupy — guards against the
        // `need > width` check above accidentally swallowing the width == need case.
        let mut cells = row("a", 3);
        cells[1].set_ch('漢');
        add_flags(&mut cells[1], flags::WIDE);
        cells[2].set_ch(' ');
        add_flags(&mut cells[2], flags::WIDE_TRAIL);
        let (out, _) = rewrap(&[src(&cells, false)], 2, 0, 0, None);
        assert_eq!(out.len(), 2, "'a' alone, then the pair on its own row");
        assert_eq!(out[0].cells[0].ch(), 'a');
        assert_eq!(out[1].cells[0].ch(), '漢');
        assert_eq!(
            out[1].cells[1].flags() & flags::WIDE_TRAIL,
            flags::WIDE_TRAIL
        );
    }
}
