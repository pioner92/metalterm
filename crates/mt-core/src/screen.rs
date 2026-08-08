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

/// Animation kinds produced by one terminal update. Durations belong to the renderer,
/// because feature toggles and Reduce Motion decide which of these are actually drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchAnimations {
    /// Rightmost column using the staggered first-write morph.
    pub max_morph_col: Option<u16>,
    pub short_morph: bool,
    pub flash: bool,
}

impl BatchAnimations {
    pub fn is_empty(self) -> bool {
        self.max_morph_col.is_none() && !self.short_morph && !self.flash
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deletion {
    pub col: u16,
    pub row: u16,
    pub ch: char,
    pub fg: u32,
}

#[derive(Debug, Clone, Copy)]
struct DeletionCandidate {
    deletion: Deletion,
    index: usize,
    /// DCH semantically deletes the character even though shifted text immediately
    /// occupies its old cell.
    force: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    ch: char,
    fg: u32,
    bg: u32,
    flags: u16,
    birth_ms: u32,
    /// True once anything has been written here. Distinguishes "first appearance" from
    /// "rewritten", which is the difference between MORPH and MORPH_SHORT.
    written: bool,
}

impl Cell {
    /// A never-used cell.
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

    /// A cell blanked by an erase or a scroll.
    ///
    /// `written` survives: the position has held content in this session, so the next
    /// write to it is a rewrite, not a first appearance. Resetting it here is what made
    /// the repaint gate useless against `top`, which erases each line before redrawing
    /// it — every write then looked like text appearing for the first time, took the
    /// 150 ms staggered morph, and was exempt from the gate. Measured: the largest
    /// update classified 1 cell out of 3406 as a rewrite.
    const fn erased(fg: u32, bg: u32) -> Self {
        Self {
            ch: ' ',
            fg,
            bg,
            flags: 0,
            birth_ms: 0,
            written: true,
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

/// Fraction of the grid which, rewritten inside a single update, marks that update a
/// **repaint** rather than a change.
///
/// EFFECTS §1a's premise is that only the changed cells animate, so the eye finds the
/// delta. That premise fails when almost everything changes at once: `top` redraws its
/// whole table each sample and does not use the alternate screen, so the §9.7 gate does
/// not apply and most of the visible characters end up mid-scramble.
///
/// 0.25 is chosen against the two workloads that matter. A `watch`-style row update or
/// htop's percentages touch well under a tenth of the grid and must keep animating —
/// that behaviour is the design's whole argument. A full-table repaint touches nearly
/// all of it. Nothing observed lands between the two.
const REPAINT_FRACTION: f64 = 0.25;

pub struct Screen {
    cells: Vec<Cell>,
    cols: u16,
    rows: u16,
    default_fg: u32,
    mode: ScreenMode,
    /// Rows touched since the last `take_dirty_rows`.
    dirty: Vec<bool>,
    /// Cells given a rewrite animation during the current update, so a repaint can take
    /// it back at the batch boundary. Deduplicated via `batch_mark`.
    batch_rewrites: Vec<u32>,
    /// Batch number in which each cell was last counted, so a cell rewritten many times
    /// inside one update counts once. Without this a program that redraws a small region
    /// repeatedly inflates the count and trips the gate — measured at 4819 % of the grid
    /// before the fix.
    batch_mark: Vec<u32>,
    batch_id: u32,
    /// Cells that lost a character during the current update (EFFECTS §7).
    deletions: Vec<Deletion>,
    deletion_candidates: Vec<DeletionCandidate>,
    deletion_mark: Vec<u32>,
    batch_animations: BatchAnimations,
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
            batch_rewrites: Vec::new(),
            batch_mark: vec![0; count],
            batch_id: 1,
            deletions: Vec::new(),
            deletion_candidates: Vec::new(),
            deletion_mark: vec![0; count],
            batch_animations: BatchAnimations::default(),
        }
    }

    /// Opens an update. Everything between here and [`Screen::finish_batch`] is one
    /// unit for the repaint test.
    pub fn begin_batch(&mut self) {
        self.batch_rewrites.clear();
        self.deletions.clear();
        self.deletion_candidates.clear();
        self.batch_animations = BatchAnimations::default();
        self.batch_id = self.batch_id.wrapping_add(1);
        if self.batch_id == 0 {
            // Wrapped: every mark is now ambiguous, so clear them.
            self.batch_mark.fill(0);
            self.deletion_mark.fill(0);
            self.batch_id = 1;
        }
    }

    /// Closes an update, revoking the rewrite animations if it turned out to be a
    /// repaint. Returns true when it did.
    ///
    /// Only *rewrites* are revoked. First appearances keep their morph: a screenful of
    /// `ls` output arriving at once is exactly the reveal the design wants, however much
    /// of the grid it covers.
    pub fn finish_batch(&mut self) -> bool {
        self.finalize_deletions();
        let limit = (self.cells.len() as f64 * REPAINT_FRACTION) as usize;
        if self.batch_rewrites.len() <= limit {
            self.batch_rewrites.clear();
            return false;
        }
        for &i in &self.batch_rewrites {
            let cell = &mut self.cells[i as usize];
            cell.flags &= !(flags::MORPH | flags::MORPH_SHORT | flags::FLASH);
        }
        self.batch_rewrites.clear();
        // Repaint suppression revokes in-place effects. First appearances are not in
        // `batch_rewrites` and deliberately retain their staggered morph.
        self.batch_animations.short_morph = false;
        self.batch_animations.flash = false;
        // A repaint clears hundreds of cells; spawning a decay burst for each would
        // bury the screen in falling debris.
        self.deletions.clear();
        true
    }

    fn note_rewrite(&mut self, index: usize, morph: u16) {
        if morph & flags::MORPH != 0 {
            let col = (index % usize::from(self.cols)) as u16;
            self.batch_animations.max_morph_col = Some(
                self.batch_animations
                    .max_morph_col
                    .map_or(col, |current| current.max(col)),
            );
        }
        self.batch_animations.short_morph |= morph & flags::MORPH_SHORT != 0;
        self.batch_animations.flash |= morph & flags::FLASH != 0;
        if morph & (flags::MORPH_SHORT | flags::FLASH) == 0 {
            return;
        }
        if self.batch_mark[index] == self.batch_id {
            return;
        }
        self.batch_mark[index] = self.batch_id;
        self.batch_rewrites.push(index as u32);
    }

    /// A character that just disappeared earns a decay burst (EFFECTS §7).
    ///
    /// Only in the primary screen: §7 says the application-clears case "gets busy in a
    /// full-screen TUI" and should be behind a setting, and the alternate screen is
    /// where that happens.
    fn note_deletion(&mut self, col: u16, row: u16, force: bool) {
        if self.mode == ScreenMode::Alternate {
            return;
        }
        let Some(index) = self.index(col, row) else {
            return;
        };
        let old = self.cells[index];
        if old.ch == ' ' || self.deletion_mark[index] == self.batch_id {
            return;
        }
        self.deletion_mark[index] = self.batch_id;
        self.deletion_candidates.push(DeletionCandidate {
            deletion: Deletion {
                col,
                row,
                ch: old.ch,
                fg: old.fg,
            },
            index,
            force,
        });
    }

    fn finalize_deletions(&mut self) {
        let candidates = std::mem::take(&mut self.deletion_candidates);
        for candidate in candidates {
            if candidate.force || self.cells[candidate.index].ch == ' ' {
                self.deletions.push(candidate.deletion);
            }
        }
    }

    pub fn batch_animations(&self) -> BatchAnimations {
        self.batch_animations
    }

    /// Characters deleted in the current update.
    pub fn deletions(&self) -> &[Deletion] {
        &self.deletions
    }

    pub fn take_deletions(&mut self) -> Vec<Deletion> {
        std::mem::take(&mut self.deletions)
    }

    /// Cells given a rewrite animation in the current, still-open update.
    pub fn batch_rewrite_count(&self) -> usize {
        self.batch_rewrites.len()
    }

    pub fn mode(&self) -> ScreenMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
    }

    /// Resizes, preserving overlapping content. Real reflow lands at S9.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.resize_dropping(cols, rows, 0);
    }

    /// Resizes, discarding `drop_top` rows from the top before copying.
    ///
    /// Shrinking has to drop rows from the *top*, not the bottom. The cursor sits near
    /// the bottom, so keeping rows 0..n and discarding the rest throws away the line the
    /// shell is about to redraw — it then repaints its prompt at the clamped row while
    /// the old prompt is still on screen above, which reads as the prompt duplicating
    /// itself on every resize.
    pub fn resize_dropping(&mut self, cols: u16, rows: u16, drop_top: u16) {
        if (cols, rows) == (self.cols, self.rows) && drop_top == 0 {
            return;
        }
        let mut next = vec![Cell::blank(self.default_fg); usize::from(cols) * usize::from(rows)];
        let copy_rows = rows.min(self.rows.saturating_sub(drop_top));
        for row in 0..copy_rows {
            let src_row = row + drop_top;
            for col in 0..cols.min(self.cols) {
                next[usize::from(row) * usize::from(cols) + usize::from(col)] =
                    self.cells[usize::from(src_row) * usize::from(self.cols) + usize::from(col)];
            }
        }
        self.cells = next;
        self.batch_mark = vec![0; self.cells.len()];
        self.deletion_mark = vec![0; self.cells.len()];
        self.batch_id = 0;
        self.batch_rewrites.clear();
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
            if ch == ' ' {
                self.note_deletion(col, row, false);
            }

            self.cells[i] = Cell {
                ch,
                fg,
                bg,
                flags: morph,
                birth_ms: now_ms,
                written: true,
            };
            self.note_rewrite(i, morph);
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
        if old.written
            && old.ch == ch
            && old.fg == fg
            && old.bg == bg
            && (old.flags & ATTR_MASK) == attrs
        {
            return;
        }

        let morph = self.morph_flags(&old, ch);
        if ch == ' ' {
            self.note_deletion(col, row, false);
        }
        self.cells[i] = Cell {
            ch,
            fg,
            bg,
            flags: morph | attrs,
            birth_ms: now_ms,
            written: true,
        };
        self.note_rewrite(i, morph);
        self.dirty[usize::from(row)] = true;
    }

    /// Which animation a write earns, given what was there before.
    fn morph_flags(&self, old: &Cell, ch: char) -> u16 {
        if self.mode == ScreenMode::Alternate {
            // Spec §9.7: in the alternate screen a full redraw rewrites everything, so
            // only genuine content changes animate.
            if old.written && old.ch != ch {
                flags::MORPH_SHORT
            } else {
                0
            }
        } else if !old.written && ch != ' ' {
            // First appearance only means *never written*. A cell holding a space that
            // was written before is still a rewrite: in a space-padded table redraw the
            // majority of changes are space↔character, and counting those as first
            // appearances made them exempt from the repaint gate — which is why `top`
            // kept scrambling after the gate went in.
            flags::MORPH
        } else {
            flags::MORPH_SHORT
        }
    }

    /// Blanks `[from_col, to_col)` on a row.
    pub fn erase_cells(&mut self, row: u16, from_col: u16, to_col: u16, bg: u32) {
        self.erase_cells_inner(row, from_col, to_col, bg, true);
    }

    fn erase_cells_inner(&mut self, row: u16, from_col: u16, to_col: u16, bg: u32, decay: bool) {
        if row >= self.rows {
            return;
        }
        let to = to_col.min(self.cols);
        for col in from_col..to {
            if decay {
                self.note_deletion(col, row, false);
            }
            let Some(i) = self.index(col, row) else {
                continue;
            };
            self.cells[i] = Cell::erased(self.default_fg, bg);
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
        let height = bottom - top + 1;
        let n = n.min(height);
        let moved = height - n;
        for offset in 0..moved {
            let row = top + offset;
            let src = usize::from(row + n) * cols;
            let dst = usize::from(row) * cols;
            self.cells.copy_within(src..src + cols, dst);
            self.dirty[usize::from(row)] = true;
        }
        for row in top + moved..=bottom {
            self.erase_cells_inner(row, 0, self.cols, bg, false);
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
            self.erase_cells_inner(row, 0, self.cols, bg, false);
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
            self.cells[i] = Cell::erased(self.default_fg, bg);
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
        for offset in 0..n {
            self.note_deletion(col + offset as u16, row, true);
        }
        self.cells.copy_within(start + n..end, start);
        for i in end - n..end {
            self.cells[i] = Cell::erased(self.default_fg, bg);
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
        let mut rows = Vec::new();
        self.take_dirty_rows_into(&mut rows);
        rows
    }

    pub fn take_dirty_rows_into(&mut self, rows: &mut Vec<u16>) {
        rows.clear();
        rows.extend(
            self.dirty
                .iter()
                .enumerate()
                .filter_map(|(i, &dirty)| dirty.then_some(i as u16)),
        );
        self.dirty.fill(false);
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
                assert_eq!(
                    c.birth_ms, 1000,
                    "column {col} re-animated but did not change"
                );
            }
        }
        // "12" → "97" changed.
        assert_eq!(s.cell(5, 0).unwrap().birth_ms, 5000);
        assert_eq!(s.cell(6, 0).unwrap().birth_ms, 5000);
        // The '%' did not.
        assert_eq!(s.cell(7, 0).unwrap().birth_ms, 1000);
    }

    #[test]
    fn an_in_place_change_uses_the_short_curve_without_a_block_flash() {
        let mut s = screen();
        s.write_row(0, "12", 1000);
        s.write_row(0, "97", 5000);
        let c = s.cell(0, 0).unwrap();
        assert_eq!(c.flags & flags::MORPH_SHORT, flags::MORPH_SHORT);
        assert_eq!(
            c.flags & flags::FLASH,
            0,
            "morph should not highlight the cell"
        );
        assert_eq!(
            c.flags & flags::MORPH,
            0,
            "should not use the staggered curve"
        );
    }

    #[test]
    fn batch_animation_tracks_morph_without_scheduling_a_flash() {
        let mut s = screen();
        s.begin_batch();
        s.put(7, 0, 'x', FG, 0, 0, 1000);
        assert_eq!(s.batch_animations().max_morph_col, Some(7));

        s.finish_batch();
        s.begin_batch();
        s.put(7, 0, 'y', FG, 0, 0, 2000);
        let animations = s.batch_animations();
        assert!(animations.short_morph);
        assert!(!animations.flash);
        assert_eq!(animations.max_morph_col, None);
    }

    #[test]
    fn unwritten_blank_tail_does_not_extend_the_morph_stagger() {
        let mut s = screen();
        s.begin_batch();
        s.write_row(0, "x", 1000);
        assert_eq!(s.batch_animations().max_morph_col, Some(0));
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

    #[test]
    fn scrolling_one_row_shifts_and_blanks_the_bottom() {
        let mut s = Screen::new(5, 3, FG);
        s.write_row(0, "one", 1000);
        s.write_row(1, "two", 1000);
        s.write_row(2, "three", 1000);

        s.scroll_up(0, 2, 1, 0);

        assert_eq!(s.cell(0, 0).unwrap().ch, 't');
        assert_eq!(s.cell(0, 1).unwrap().ch, 't');
        assert_eq!(s.cell(0, 2), None);
    }

    #[test]
    fn scrolling_the_full_height_blanks_without_underflow() {
        for amount in [3, u16::MAX] {
            let mut s = Screen::new(5, 3, FG);
            s.write_row(0, "one", 1000);
            s.write_row(1, "two", 1000);
            s.write_row(2, "three", 1000);

            s.scroll_up(0, 2, amount, 0);

            for row in 0..3 {
                assert_eq!(s.cell(0, row), None, "row {row} survived scroll {amount}");
            }
        }
    }
}

#[cfg(test)]
mod repaint_tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;

    /// A 20x10 grid: 200 cells, so the repaint threshold is 50.
    fn screen() -> Screen {
        Screen::new(20, 10, FG)
    }

    fn animated(s: &Screen, col: u16, row: u16) -> u16 {
        s.cell(col, row).map_or(0, |c| {
            c.flags & (flags::MORPH | flags::MORPH_SHORT | flags::FLASH)
        })
    }

    #[test]
    fn a_small_in_place_update_keeps_its_animation() {
        // The behaviour EFFECTS §1a exists for: a few characters change and they morph.
        let mut s = screen();
        s.write_row(0, "cpu  12%", 1000);
        s.finish_batch();

        s.begin_batch();
        s.write_row(0, "cpu  97%", 5000);
        assert!(!s.finish_batch(), "a two-character change is not a repaint");
        assert_ne!(animated(&s, 5, 0), 0, "the changed digit should animate");
    }

    /// The `top` case: one update rewrites most of the grid, so it is a repaint and
    /// nothing should scramble.
    #[test]
    fn a_full_table_repaint_revokes_its_animations() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
        }
        assert!(
            s.finish_batch(),
            "a whole-grid rewrite should count as a repaint"
        );

        for row in 0..10 {
            assert_eq!(
                animated(&s, 0, row),
                0,
                "row {row} still animates after a repaint"
            );
        }
        // The content and birth still updated — only the animation was revoked.
        assert_eq!(s.cell(0, 0).unwrap().ch, 'b');
    }

    /// First appearances are never revoked, however much of the grid they cover: a
    /// screenful of `ls` output arriving at once is the reveal the design wants.
    #[test]
    fn a_first_paint_of_the_whole_grid_still_morphs() {
        let mut s = screen();
        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "first appearance!!!!", 1000);
        }
        assert!(
            !s.finish_batch(),
            "first writes must not count as a repaint"
        );
        assert_eq!(
            animated(&s, 0, 0) & flags::MORPH,
            flags::MORPH,
            "a first paint lost its morph"
        );
    }

    #[test]
    fn the_threshold_sits_between_the_two_workloads() {
        // Just under: 4 rows of 20 = 80 cells... too many. Use 2 rows = 40 < 50.
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for row in 0..2 {
            s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 5000);
        }
        assert!(!s.finish_batch(), "40 of 200 cells should not be a repaint");
        assert_ne!(animated(&s, 0, 0), 0);

        s.begin_batch();
        for row in 0..4 {
            s.write_row(row, "cccccccccccccccccccc", 9000);
        }
        assert!(s.finish_batch(), "80 of 200 cells should be a repaint");
        assert_eq!(animated(&s, 0, 0), 0);
    }

    #[test]
    fn batches_do_not_leak_into_each_other() {
        let mut s = screen();
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        // A repaint, then a small change. The small change must keep its animation.
        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 2000);
        }
        assert!(s.finish_batch());

        s.begin_batch();
        s.write_row(0, "Xbbbbbbbbbbbbbbbbbbb", 3000);
        assert!(
            !s.finish_batch(),
            "the previous repaint leaked into this batch"
        );
        assert_ne!(animated(&s, 0, 0), 0, "the small change lost its animation");
    }
}

#[cfg(test)]
mod batch_dedup_tests {
    use super::*;

    #[test]
    fn a_cell_rewritten_twice_in_one_update_counts_once() {
        // A program redrawing the same small region repeatedly must not be mistaken for
        // a full repaint.
        let mut s = Screen::new(20, 10, 0xefec_e7ff);
        s.write_row(0, "aaaa", 1000);
        s.finish_batch();

        s.begin_batch();
        for i in 0..50 {
            s.write_row(0, if i % 2 == 0 { "bbbb" } else { "cccc" }, 2000);
        }
        let counted = s.batch_rewrite_count();
        assert!(
            counted <= 20,
            "counted {counted} rewrites on a 20-column row — duplicates are not deduped"
        );
        assert!(
            !s.finish_batch(),
            "repeated small writes tripped the repaint gate"
        );
    }

    #[test]
    fn the_count_never_exceeds_the_grid() {
        let mut s = Screen::new(20, 10, 0xefec_e7ff);
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for _ in 0..5 {
            for row in 0..10 {
                s.write_row(row, "bbbbbbbbbbbbbbbbbbbb", 2000);
            }
        }
        assert!(
            s.batch_rewrite_count() <= 200,
            "counted {} of 200 cells",
            s.batch_rewrite_count()
        );
    }
}

#[cfg(test)]
mod deletion_tests {
    use super::*;

    const FG: u32 = 0xefec_e7ff;

    #[test]
    fn a_character_becoming_a_space_is_a_deletion() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "abc", 1000);
        s.finish_batch();

        s.begin_batch();
        s.put(2, 0, ' ', FG, 0, 0, 2000);
        s.finish_batch();
        assert_eq!(
            s.deletions(),
            &[Deletion {
                col: 2,
                row: 0,
                ch: 'c',
                fg: FG,
            }]
        );
    }

    #[test]
    fn writing_a_character_is_not_a_deletion() {
        let mut s = Screen::new(20, 4, FG);
        s.begin_batch();
        s.write_row(0, "abc", 1000);
        assert!(
            s.deletions().is_empty(),
            "a first write reported a deletion"
        );

        s.finish_batch();
        s.begin_batch();
        s.put(0, 0, 'z', FG, 0, 0, 2000);
        assert!(
            s.deletions().is_empty(),
            "a replacement reported a deletion"
        );
    }

    #[test]
    fn the_alternate_screen_does_not_spawn_decay() {
        // EFFECTS §7 gates the application-clears case; a TUI would be a blizzard.
        let mut s = Screen::new(20, 4, FG);
        s.set_mode(ScreenMode::Alternate);
        s.write_row(0, "abc", 1000);
        s.finish_batch();
        s.begin_batch();
        s.put(0, 0, ' ', FG, 0, 0, 2000);
        s.finish_batch();
        assert!(s.deletions().is_empty());
    }

    #[test]
    fn a_repaint_discards_its_deletions() {
        let mut s = Screen::new(20, 10, FG);
        for row in 0..10 {
            s.write_row(row, "aaaaaaaaaaaaaaaaaaaa", 1000);
        }
        s.finish_batch();

        s.begin_batch();
        for row in 0..10 {
            s.write_row(row, "", 2000);
        }
        assert!(s.finish_batch(), "clearing the grid should be a repaint");
        assert!(
            s.deletions().is_empty(),
            "a repaint kept {} deletions",
            s.deletions().len()
        );
    }

    #[test]
    fn deletions_are_drained_each_update() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "abc", 1000);
        s.finish_batch();
        s.begin_batch();
        s.put(0, 0, ' ', FG, 0, 0, 2000);
        s.finish_batch();
        assert_eq!(s.deletions().len(), 1);
        s.begin_batch();
        assert!(
            s.deletions().is_empty(),
            "deletions leaked into the next update"
        );
    }

    #[test]
    fn erase_and_delete_commands_capture_the_removed_character_and_colour() {
        let red = 0xff00_00ff;
        let mut s = Screen::new(20, 4, FG);
        s.put(0, 0, 'a', red, 0, 0, 1000);
        s.put(1, 0, 'b', FG, 0, 0, 1000);
        s.finish_batch();

        s.begin_batch();
        s.erase_cells(0, 0, 1, 0);
        s.delete_cells(0, 1, 1, 0);
        s.finish_batch();

        assert!(s.deletions().contains(&Deletion {
            col: 0,
            row: 0,
            ch: 'a',
            fg: red,
        }));
        assert!(s.deletions().contains(&Deletion {
            col: 1,
            row: 0,
            ch: 'b',
            fg: FG,
        }));
    }

    #[test]
    fn clearing_and_refilling_a_cell_in_one_batch_is_not_a_deletion() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "a", 1000);
        s.finish_batch();

        s.begin_batch();
        s.erase_cells(0, 0, 1, 0);
        s.put(0, 0, 'a', FG, 0, 0, 2000);
        s.finish_batch();
        assert!(s.deletions().is_empty());
    }

    #[test]
    fn scrolling_does_not_turn_moved_text_into_decay() {
        let mut s = Screen::new(20, 4, FG);
        s.write_row(0, "one", 1000);
        s.write_row(1, "two", 1000);
        s.finish_batch();

        s.begin_batch();
        s.scroll_up(0, 3, 1, 0);
        s.finish_batch();
        assert!(s.deletions().is_empty());
    }
}
