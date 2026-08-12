//! Rewrapping a stream of rows at a new column count.
//!
//! Kept free of `Screen` on purpose. The cases that matter — a wide pair landing on the
//! boundary, a round trip through a narrower width, a point in the middle of a continued
//! line — are properties of the rewrap itself, and testing them through a screen would
//! only add ways to be wrong.

use crate::screen::{Cell, Marks, NO_MARKS, flags};

/// One row going in.
///
/// Borrowed: the caller owns either a live grid or a history line, and neither wants to
/// be cloned to be read.
pub(crate) struct SourceRow<'a> {
    pub cells: &'a [Cell],
    pub marks: Option<&'a [Marks]>,
    /// This row's logical line continues on the next.
    pub wrapped: bool,
}

/// One row coming out, already `new_cols` wide.
pub(crate) struct OutRow {
    pub cells: Vec<Cell>,
    pub marks: Option<Vec<Marks>>,
    pub wrapped: bool,
    /// Where each cell of this row sat before the rewrap, as an index into the input
    /// rows and a column, packed. [`NO_SOURCE`] for a column nothing landed in.
    ///
    /// The rewrap is the only thing that ever knows this, and `EFFECTS` §9's settle is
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
/// `TERMINAL_CORE` §5: the rewrap computes this anyway, and three separate consumers need
/// it — the absolute-line remap, the viewport anchor, and eventually the `EFFECTS` §9
/// settle. So it is returned rather than thrown away.
pub struct ReflowMap {
    base_old: u64,
    base_new: u64,
    new_cols: u16,
    /// For each old row, where its column 0 landed: (new row offset, new column).
    starts: Vec<(u32, u16)>,
}

impl ReflowMap {
    /// Where old `(line, col)` is now.
    ///
    /// A line outside the rewrapped span answers with itself. That is what makes a
    /// bounded pass work: the history above the window was not touched, so its lines
    /// keep their numbers.
    ///
    /// A wide pair vacating the last column of a row can shift the answer by one column.
    /// That is cosmetic — the consumers are a prompt's start column and an object's
    /// anchor — and exactness would mean storing a position per cell rather than per row.
    #[must_use]
    pub fn point(&self, line: u64, col: u16) -> (u64, u16) {
        let Some(index) = line.checked_sub(self.base_old) else {
            return (line, col);
        };
        let Some(&(row, start_col)) = self.starts.get(index as usize) else {
            return (line, col);
        };
        let cols = u32::from(self.new_cols.max(1));
        let offset = u32::from(start_col) + u32::from(col);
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
pub(crate) fn rewrap(
    rows: &[SourceRow<'_>],
    new_cols: u16,
    base_old: u64,
    base_new: u64,
) -> (Vec<OutRow>, ReflowMap) {
    let new_cols = new_cols.max(1);
    let width = usize::from(new_cols);
    let mut out: Vec<OutRow> = Vec::new();
    let mut starts: Vec<(u32, u16)> = Vec::with_capacity(rows.len());

    let default_fg = rows
        .iter()
        .find_map(|row| row.cells.first().map(|cell| cell.fg))
        .unwrap_or(0xffff_ffff);
    let any_marks = rows.iter().any(|row| row.marks.is_some());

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
        let last_len = rows[end]
            .cells
            .iter()
            .rposition(|cell| cell.ch != ' ' || cell.bg != 0)
            .map_or(0, |i| i + 1);

        // Every logical line begins on a fresh row.
        out.push(OutRow {
            cells: vec![Cell::blank(default_fg); width],
            marks: any_marks.then(|| vec![NO_MARKS; width]),
            wrapped: false,
            from: vec![NO_SOURCE; width],
        });
        col = 0;

        for (n, source) in rows[start..=end].iter().enumerate() {
            let len = if start + n == end {
                last_len
            } else {
                source.cells.len()
            };
            // Recorded before any of this row is emitted: the entry has to describe
            // where *this* row's column 0 landed, not where the row finished.
            starts.push(((out.len() - 1) as u32, col as u16));

            let mut i = 0;
            while i < len {
                let cell = source.cells[i];
                let wide = cell.flags & flags::WIDE != 0;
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
                    continue;
                }
                if col + need > width {
                    out.last_mut().expect("a row is always open").wrapped = true;
                    out.push(OutRow {
                        cells: vec![Cell::blank(default_fg); width],
                        marks: any_marks.then(|| vec![NO_MARKS; width]),
                        wrapped: false,
                        from: vec![NO_SOURCE; width],
                    });
                    col = 0;
                }
                let target = out.last_mut().expect("a row is always open");
                target.cells[col] = cell;
                target.from[col] = pack_source(start + n, i);
                if let (Some(dst), Some(src)) = (target.marks.as_mut(), source.marks) {
                    dst[col] = src.get(i).copied().unwrap_or(NO_MARKS);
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
                    col += 1;
                    i += 1;
                }
            }
        }
    }

    let map = ReflowMap {
        base_old,
        base_new,
        new_cols,
        starts,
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
            cells[i].ch = ch;
            cells[i].written = true;
        }
        cells
    }

    fn src(cells: &[Cell], wrapped: bool) -> SourceRow<'_> {
        SourceRow {
            cells,
            marks: None,
            wrapped,
        }
    }

    fn text_of(out: &OutRow) -> String {
        out.cells
            .iter()
            .map(|c| c.ch)
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn a_wrapped_pair_rejoins_and_splits_at_the_new_width() {
        let a = row("abcde", 5);
        let b = row("fgh", 5);
        let (out, _) = rewrap(&[src(&a, true), src(&b, false)], 4, 0, 0);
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
        let (out, _) = rewrap(&[src(&a, false), src(&b, false)], 10, 0, 0);
        assert_eq!(out.len(), 2, "widening must not merge two separate lines");
        assert_eq!(text_of(&out[0]), "abcde");
        assert_eq!(text_of(&out[1]), "fgh");
    }

    #[test]
    fn narrowing_then_widening_restores_the_original() {
        let a = row("abcdefghij", 10);
        let narrowed = rewrap(&[src(&a, false)], 3, 0, 0).0;
        let cells: Vec<Vec<Cell>> = narrowed.iter().map(|r| r.cells.clone()).collect();
        let again: Vec<SourceRow<'_>> = cells
            .iter()
            .zip(&narrowed)
            .map(|(cells, r)| src(cells, r.wrapped))
            .collect();
        let (out, _) = rewrap(&again, 10, 0, 0);
        assert_eq!(out.len(), 1);
        assert_eq!(text_of(&out[0]), "abcdefghij");
    }

    #[test]
    fn a_wide_pair_moves_down_rather_than_splitting() {
        let mut cells = row("abc", 4);
        // A double-width character occupying the last two columns of a 4-wide row.
        cells[2].ch = '漢';
        cells[2].flags |= flags::WIDE;
        cells[3].ch = ' ';
        cells[3].flags |= flags::WIDE_TRAIL;
        let (out, _) = rewrap(&[src(&cells, false)], 3, 0, 0);
        assert_eq!(out.len(), 2, "the pair could not fit beside 'ab'");
        assert_eq!(out[0].cells[2].ch, ' ', "column vacated for the pair");
        assert_eq!(out[0].cells[2].flags & flags::WIDE, 0);
        assert_eq!(out[1].cells[0].ch, '漢');
        assert_eq!(
            out[1].cells[1].flags & flags::WIDE_TRAIL,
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
            wrapped: false,
        }];
        let (out, _) = rewrap(&rows, 3, 0, 0);
        assert_eq!(text_of(&out[1]), "de");
        assert_eq!(out[1].marks.as_ref().unwrap()[1][0], '\u{0301}');
    }

    #[test]
    fn the_map_follows_a_point_into_the_middle_of_a_rewrapped_line() {
        let a = row("abcde", 5);
        let b = row("fgh", 5);
        let (_, map) = rewrap(&[src(&a, true), src(&b, false)], 4, 0, 0);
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
        let (_, map) = rewrap(&[src(&a, false)], 5, 700, 40);
        assert_eq!(map.point(700, 2), (40, 2));
    }

    #[test]
    fn a_line_below_the_span_answers_with_itself() {
        // What a bounded pass relies on: the untouched history above the window keeps
        // its own numbers.
        let a = row("abcde", 5);
        let (_, map) = rewrap(&[src(&a, false)], 5, 700, 700);
        assert_eq!(map.point(12, 3), (12, 3));
    }

    #[test]
    fn a_blank_buffer_rewraps_to_nothing() {
        let (out, map) = rewrap(&[], 10, 0, 0);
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
        let wide_cell = Cell {
            ch: '\u{4e2d}',
            flags: flags::WIDE,
            ..Cell::blank(0)
        }; // 中
        let trail = Cell {
            flags: flags::WIDE_TRAIL,
            ..Cell::blank(0)
        };
        let row = SourceRow {
            cells: &[wide_cell, trail],
            marks: None,
            wrapped: false,
        };
        // Must not panic; a wide cell that cannot fit a 1-column row is dropped/blanked,
        // not written out of bounds.
        let (out, _map) = rewrap(&[row], 1, 0, 0);
        assert_eq!(out.len(), 1, "no extra blank row from the guard");
        assert_eq!(out[0].cells.len(), 1);
        assert_eq!(
            out[0].cells[0].ch, ' ',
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
        cells[1].ch = '漢';
        cells[1].flags |= flags::WIDE;
        cells[2].flags |= flags::WIDE_TRAIL;
        cells[3].ch = 'b';
        let (out, _) = rewrap(&[src(&cells, false)], 1, 0, 0);
        assert_eq!(out.len(), 2, "'a' and 'b' survive, one per row");
        assert_eq!(out[0].cells[0].ch, 'a');
        assert_eq!(out[1].cells[0].ch, 'b');
        assert_eq!(out[0].from[0], pack_source(0, 0));
        assert_eq!(out[1].from[0], pack_source(0, 3));
        assert!(
            out[0].wrapped,
            "the dropped pair still ends the row, same as an overflow"
        );
    }

    #[test]
    fn a_wide_pair_exactly_fills_a_two_column_row() {
        // The narrowest width a wide pair *can* still occupy — guards against the
        // `need > width` check above accidentally swallowing the width == need case.
        let mut cells = row("a", 3);
        cells[1].ch = '漢';
        cells[1].flags |= flags::WIDE;
        cells[2].ch = ' ';
        cells[2].flags |= flags::WIDE_TRAIL;
        let (out, _) = rewrap(&[src(&cells, false)], 2, 0, 0);
        assert_eq!(out.len(), 2, "'a' alone, then the pair on its own row");
        assert_eq!(out[0].cells[0].ch, 'a');
        assert_eq!(out[1].cells[0].ch, '漢');
        assert_eq!(out[1].cells[1].flags & flags::WIDE_TRAIL, flags::WIDE_TRAIL);
    }
}
