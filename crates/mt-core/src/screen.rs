//! A writable screen with character-level damage tracking.
//!
//! This is where EFFECTS §1a and §3 are actually decided. The renderer cannot know
//! which cells *changed* — only the thing doing the writing can, and it only knows while
//! it still holds the old value. So the diff happens here, at write time, and the
//! renderer just reads `birth_ms` and `flags` (TERMINAL_CORE §3).
//!
//! At S3 the writer is a scripted demo. At S4 it is the VT parser, calling the same
//! `write_row`.

use crate::source::{GridSource, SourceCell};

/// Cell attribute bits. Must match `mt_gpu::grid::flags`.
/// Bits that describe appearance rather than animation. Preserved across a write and
/// compared when deciding whether a cell changed.
pub const ATTR_MASK: u16 = flags::BOLD
    | flags::ITALIC
    | flags::UNDERLINE
    | flags::STRIKE
    | flags::WIDE
    | flags::CURSOR_CELL;

pub mod flags {
    /// Newly written: 150 ms resolve with a per-column stagger (EFFECTS §1).
    pub const MORPH: u16 = 1 << 0;
    /// Rewritten in place: 130 ms resolve, no stagger (EFFECTS §1, "Typed input").
    pub const MORPH_SHORT: u16 = 1 << 1;
    /// Changed in place: background pulse (EFFECTS §3).
    pub const FLASH: u16 = 1 << 2;
    pub const BOLD: u16 = 1 << 3;
    pub const ITALIC: u16 = 1 << 4;
    pub const UNDERLINE: u16 = 1 << 5;
    pub const STRIKE: u16 = 1 << 6;
    pub const WIDE: u16 = 1 << 7;
    pub const CURSOR_CELL: u16 = 1 << 8;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    ch: char,
    fg: u32,
    bg: u32,
    flags: u16,
    birth_ms: u32,
    /// True once anything has been written here. Distinguishes "first appearance" from
    /// "rewritten", which is the difference between MORPH and MORPH_SHORT|FLASH.
    written: bool,
}

impl Cell {
    const fn blank(fg: u32) -> Self {
        Self {
            ch: ' ',
            fg,
            bg: 0,
            flags: 0,
            birth_ms: 0,
            written: false,
        }
    }
}

/// How the alternate screen buffer changes morph behaviour (spec §9.7).
///
/// The handoff states no rule here, and without one a full redraw in `vim` or `tmux`
/// re-births every cell and scrambles the whole screen. In the alternate screen, morph
/// fires only on cells whose content actually changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenMode {
    Primary,
    Alternate,
}

pub struct Screen {
    cells: Vec<Cell>,
    cols: u16,
    rows: u16,
    default_fg: u32,
    mode: ScreenMode,
    /// Rows touched since the last `take_dirty_rows`.
    dirty: Vec<bool>,
}

impl Screen {
    pub fn new(cols: u16, rows: u16, default_fg: u32) -> Self {
        let count = usize::from(cols) * usize::from(rows);
        Self {
            cells: vec![Cell::blank(default_fg); count],
            cols,
            rows,
            default_fg,
            mode: ScreenMode::Primary,
            dirty: vec![false; usize::from(rows)],
        }
    }

    pub fn mode(&self) -> ScreenMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
    }

    /// Resizes, preserving overlapping content. Real reflow lands at S9.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        let mut next = vec![Cell::blank(self.default_fg); usize::from(cols) * usize::from(rows)];
        for row in 0..rows.min(self.rows) {
            for col in 0..cols.min(self.cols) {
                next[usize::from(row) * usize::from(cols) + usize::from(col)] =
                    self.cells[usize::from(row) * usize::from(self.cols) + usize::from(col)];
            }
        }
        self.cells = next;
        self.cols = cols;
        self.rows = rows;
        self.dirty = vec![true; usize::from(rows)];
    }

    fn index(&self, col: u16, row: u16) -> Option<usize> {
        (col < self.cols && row < self.rows)
            .then(|| usize::from(row) * usize::from(self.cols) + usize::from(col))
    }

    /// Writes a row, giving a fresh `birth_ms` **only** to cells whose content changed.
    ///
    /// This is EFFECTS §1a, and it is what makes the effect functional rather than
    /// decorative: in a `top`-style redraw the numbers visibly recompute while the
    /// process names stay perfectly still.
    pub fn write_row(&mut self, row: u16, text: &str, now_ms: u32) {
        self.write_row_styled(row, text, self.default_fg, 0, now_ms);
    }

    pub fn write_row_styled(&mut self, row: u16, text: &str, fg: u32, bg: u32, now_ms: u32) {
        if row >= self.rows {
            return;
        }
        let mut chars = text.chars();
        let mut changed_any = false;

        for col in 0..self.cols {
            let ch = chars.next().unwrap_or(' ');
            let Some(i) = self.index(col, row) else {
                continue;
            };
            let old = self.cells[i];

            if old.written && old.ch == ch && old.fg == fg && old.bg == bg {
                // Unchanged: keep its birth so it does not re-animate.
                continue;
            }
            changed_any = true;

            let morph = self.morph_flags(&old, ch);

            self.cells[i] = Cell {
                ch,
                fg,
                bg,
                flags: morph,
                birth_ms: now_ms,
                written: true,
            };
        }

        if changed_any {
            self.dirty[usize::from(row)] = true;
        }
    }

    /// Writes one cell, preserving the diff semantics: an unchanged cell keeps its
    /// birth and does not re-animate.
    ///
    /// This is the primitive the VT parser uses. `write_row` is the same logic applied
    /// to a whole row.
    #[allow(clippy::too_many_arguments)]
    pub fn put(&mut self, col: u16, row: u16, ch: char, fg: u32, bg: u32, attrs: u16, now_ms: u32) {
        let Some(i) = self.index(col, row) else {
            return;
        };
        let old = self.cells[i];
        let attrs = attrs & ATTR_MASK;
        if old.written && old.ch == ch && old.fg == fg && old.bg == bg && (old.flags & ATTR_MASK) == attrs {
            return;
        }

        let morph = self.morph_flags(&old, ch);
        self.cells[i] = Cell {
            ch,
            fg,
            bg,
            flags: morph | attrs,
            birth_ms: now_ms,
            written: true,
        };
        self.dirty[usize::from(row)] = true;
    }

    /// Which animation a write earns, given what was there before.
    fn morph_flags(&self, old: &Cell, ch: char) -> u16 {
        if self.mode == ScreenMode::Alternate {
            // Spec §9.7: in the alternate screen a full redraw rewrites everything, so
            // only genuine content changes animate.
            if old.written && old.ch != ch {
                flags::MORPH_SHORT | flags::FLASH
            } else {
                0
            }
        } else if !old.written || old.ch == ' ' {
            flags::MORPH
        } else {
            flags::MORPH_SHORT | flags::FLASH
        }
    }

    /// Blanks `[from_col, to_col)` on a row.
    pub fn erase_cells(&mut self, row: u16, from_col: u16, to_col: u16, bg: u32) {
        if row >= self.rows {
            return;
        }
        let to = to_col.min(self.cols);
        for col in from_col..to {
            let Some(i) = self.index(col, row) else { continue };
            self.cells[i] = Cell {
                bg,
                ..Cell::blank(self.default_fg)
            };
        }
        if from_col < to {
            self.dirty[usize::from(row)] = true;
        }
    }

    /// Scrolls `[top, bottom]` up by `n` rows, blanking the rows exposed at the bottom.
    ///
    /// Moved cells keep their `birth_ms`: they did not change, they moved. Re-birthing
    /// them would make every scroll re-animate the whole screen.
    pub fn scroll_up(&mut self, top: u16, bottom: u16, n: u16, bg: u32) {
        if n == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let n = n.min(bottom - top + 1);
        for row in top..=bottom - n {
            let src = usize::from(row + n) * cols;
            let dst = usize::from(row) * cols;
            self.cells.copy_within(src..src + cols, dst);
            self.dirty[usize::from(row)] = true;
        }
        for row in bottom - n + 1..=bottom {
            self.erase_cells(row, 0, self.cols, bg);
        }
    }

    /// Scrolls `[top, bottom]` down by `n` rows.
    pub fn scroll_down(&mut self, top: u16, bottom: u16, n: u16, bg: u32) {
        if n == 0 || top > bottom || bottom >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let n = n.min(bottom - top + 1);
        for row in (top + n..=bottom).rev() {
            let src = usize::from(row - n) * cols;
            let dst = usize::from(row) * cols;
            self.cells.copy_within(src..src + cols, dst);
            self.dirty[usize::from(row)] = true;
        }
        for row in top..top + n {
            self.erase_cells(row, 0, self.cols, bg);
        }
    }

    /// Inserts `n` blank cells at `col`, shifting the rest of the row right.
    pub fn insert_cells(&mut self, row: u16, col: u16, n: u16, bg: u32) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        let base = usize::from(row) * usize::from(self.cols);
        let start = base + usize::from(col);
        let end = base + usize::from(self.cols);
        let n = usize::from(n).min(end - start);
        self.cells.copy_within(start..end - n, start + n);
        for i in start..start + n {
            self.cells[i] = Cell {
                bg,
                ..Cell::blank(self.default_fg)
            };
        }
        self.dirty[usize::from(row)] = true;
    }

    /// Deletes `n` cells at `col`, shifting the rest of the row left.
    pub fn delete_cells(&mut self, row: u16, col: u16, n: u16, bg: u32) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        let base = usize::from(row) * usize::from(self.cols);
        let start = base + usize::from(col);
        let end = base + usize::from(self.cols);
        let n = usize::from(n).min(end - start);
        self.cells.copy_within(start + n..end, start);
        for i in end - n..end {
            self.cells[i] = Cell {
                bg,
                ..Cell::blank(self.default_fg)
            };
        }
        self.dirty[usize::from(row)] = true;
    }

    pub fn clear(&mut self) {
        self.cells.fill(Cell::blank(self.default_fg));
        self.dirty.fill(true);
    }

    /// Rows changed since the last call.
    /// Marks every row dirty. Used when a whole screen is swapped in.
    pub fn mark_all_dirty(&mut self) {
        self.dirty.fill(true);
    }

    pub fn take_dirty_rows(&mut self) -> Vec<u16> {
        let rows: Vec<u16> = self
            .dirty
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| d.then_some(i as u16))
            .collect();
        self.dirty.fill(false);
        rows
    }

    pub fn has_dirty_rows(&self) -> bool {
        self.dirty.iter().any(|&d| d)
    }
}

impl GridSource for Screen {
    fn cols(&self) -> u16 {
        self.cols
    }

    fn rows(&self) -> u16 {
        self.rows
    }

    fn cell(&self, col: u16, row: u16) -> Option<SourceCell> {
        let cell = self.cells[self.index(col, row)?];
        if cell.ch == ' ' && cell.bg == 0 {
            return None;
        }
        Some(SourceCell {
            ch: cell.ch,
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags,
            birth_ms: cell.birth_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;

    fn screen() -> Screen {
        Screen::new(20, 4, FG)
    }

    #[test]
    fn a_first_write_morphs_with_the_long_curve() {
        let mut s = screen();
        s.write_row(0, "abc", 1000);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.ch, 'a');
        assert_eq!(c.flags & flags::MORPH, flags::MORPH);
        assert_eq!(c.flags & flags::FLASH, 0, "a first write is not a change");
        assert_eq!(c.birth_ms, 1000);
    }

    #[test]
    fn rewriting_the_same_text_changes_nothing() {
        let mut s = screen();
        s.write_row(0, "abc", 1000);
        s.take_dirty_rows();
        s.write_row(0, "abc", 5000);

        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.birth_ms, 1000, "an unchanged cell must keep its birth");
        assert!(!s.has_dirty_rows(), "an identical rewrite dirtied the row");
    }

    /// EFFECTS §1a, the highest-value behaviour in the whole design: only the cells that
    /// actually changed re-animate.
    #[test]
    fn only_changed_cells_get_a_fresh_birth() {
        let mut s = screen();
        s.write_row(0, "cpu  12%", 1000);
        s.write_row(0, "cpu  97%", 5000);

        // "cpu  " is unchanged and must not re-animate.
        for col in 0..5 {
            if let Some(c) = s.cell(col, 0) {
                assert_eq!(c.birth_ms, 1000, "column {col} re-animated but did not change");
            }
        }
        // "12" → "97" changed.
        assert_eq!(s.cell(5, 0).unwrap().birth_ms, 5000);
        assert_eq!(s.cell(6, 0).unwrap().birth_ms, 5000);
        // The '%' did not.
        assert_eq!(s.cell(7, 0).unwrap().birth_ms, 1000);
    }

    #[test]
    fn an_in_place_change_uses_the_short_curve_and_flashes() {
        let mut s = screen();
        s.write_row(0, "12", 1000);
        s.write_row(0, "97", 5000);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.flags & flags::MORPH_SHORT, flags::MORPH_SHORT);
        assert_eq!(c.flags & flags::FLASH, flags::FLASH);
        assert_eq!(c.flags & flags::MORPH, 0, "should not use the staggered curve");
    }

    #[test]
    fn text_shorter_than_the_row_blanks_the_tail() {
        let mut s = screen();
        s.write_row(0, "abcdef", 1000);
        s.write_row(0, "ab", 2000);
        assert_eq!(s.cell(2, 0), None, "tail was not cleared");
        assert_eq!(s.cell(1, 0).unwrap().ch, 'b');
    }

    #[test]
    fn text_longer_than_the_row_is_clipped() {
        let mut s = screen();
        let long = "x".repeat(100);
        s.write_row(0, &long, 1000);
        assert!(s.cell(19, 0).is_some());
        assert_eq!(s.cell(20, 0), None);
    }

    /// Spec §9.7. Without this, a full-screen redraw in vim scrambles the whole screen.
    #[test]
    fn the_alternate_screen_does_not_morph_on_a_full_redraw() {
        let mut s = screen();
        s.set_mode(ScreenMode::Alternate);

        // First paint of an alt-screen app: no morph at all.
        s.write_row(0, "NORMAL", 1000);
        assert_eq!(
            s.cell(0, 0).unwrap().flags,
            0,
            "alt-screen first paint should not animate"
        );

        // A redraw that changes nothing: still nothing.
        s.write_row(0, "NORMAL", 2000);
        assert_eq!(s.cell(0, 0).unwrap().flags, 0);

        // A genuine content change does animate, on the short curve.
        s.write_row(0, "INSERT", 3000);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.flags & flags::MORPH_SHORT, flags::MORPH_SHORT);
        assert_eq!(c.birth_ms, 3000);
    }

    #[test]
    fn the_primary_screen_still_morphs_on_first_write() {
        let mut s = screen();
        s.set_mode(ScreenMode::Primary);
        s.write_row(0, "hello", 1000);
        assert_eq!(s.cell(0, 0).unwrap().flags & flags::MORPH, flags::MORPH);
    }

    #[test]
    fn dirty_rows_are_reported_once_and_drained() {
        let mut s = screen();
        s.write_row(1, "a", 1000);
        s.write_row(3, "b", 1000);
        assert_eq!(s.take_dirty_rows(), vec![1, 3]);
        assert_eq!(s.take_dirty_rows(), Vec::<u16>::new(), "not drained");
    }

    #[test]
    fn writing_past_the_last_row_is_ignored() {
        let mut s = screen();
        s.write_row(99, "nope", 1000);
        assert!(!s.has_dirty_rows());
    }

    #[test]
    fn resize_preserves_overlapping_content() {
        let mut s = screen();
        s.write_row(0, "abcdef", 1000);
        s.resize(3, 2);
        assert_eq!((s.cols(), s.rows()), (3, 2));
        assert_eq!(s.cell(0, 0).unwrap().ch, 'a');
        assert_eq!(s.cell(2, 0).unwrap().ch, 'c');
        assert_eq!(s.cell(3, 0), None);
    }
}
