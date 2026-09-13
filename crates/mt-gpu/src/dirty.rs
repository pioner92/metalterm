//! Per-slot staleness bookkeeping for the frames-in-flight ring.
//!
//! A row changes once on the CPU but must be copied into all `FRAMES_IN_FLIGHT`
//! instance buffers, once each, as their turns come round. This tracks which slot still
//! owes which rows, and — the part that matters — bounds the queue so a slot that never
//! renders cannot grow one without limit.

use crate::text::FRAMES_IN_FLIGHT;

/// What a slot must re-upload before it can be drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotWork {
    /// Nothing changed since this slot was last written.
    None,
    /// Row metadata only: 16 bytes a row, and it changes independently of glyphs.
    RowInfo,
    /// The listed rows of the instance buffer, plus row metadata if it was also stale.
    Rows { row_info: bool },
    /// Glyph table, row metadata, and every instance.
    Everything,
}

#[derive(Debug)]
pub struct SlotDirty {
    all: [bool; FRAMES_IN_FLIGHT],
    row_info: [bool; FRAMES_IN_FLIGHT],
    rows: [Vec<u16>; FRAMES_IN_FLIGHT],
}

impl Default for SlotDirty {
    fn default() -> Self {
        Self::new()
    }
}

impl SlotDirty {
    /// A fresh tracker owes every slot a full upload.
    pub fn new() -> Self {
        Self {
            all: [true; FRAMES_IN_FLIGHT],
            row_info: [true; FRAMES_IN_FLIGHT],
            rows: [const { Vec::new() }; FRAMES_IN_FLIGHT],
        }
    }

    /// Everything is stale: resize, first paint, a new glyph table.
    pub fn mark_all(&mut self) {
        self.all = [true; FRAMES_IN_FLIGHT];
        self.row_info = [true; FRAMES_IN_FLIGHT];
        for rows in &mut self.rows {
            rows.clear();
        }
    }

    /// Semantic row metadata changed; glyph instances did not.
    pub fn mark_row_info(&mut self) {
        self.row_info = [true; FRAMES_IN_FLIGHT];
    }

    /// These rows changed. `grid_rows` is the height of the grid, and doubles as the
    /// queue bound.
    ///
    /// Past `grid_rows` entries a slot's queue is guaranteed to hold duplicates, so a
    /// full upload costs no more GPU work than replaying the list and costs no memory.
    /// Without this an occluded window — which keeps parsing, deliberately, to apply
    /// backpressure to the pty — queues rows forever and never drains them.
    pub fn mark_rows(&mut self, changed: &[u16], grid_rows: u16) {
        let cap = usize::from(grid_rows);
        for slot in 0..FRAMES_IN_FLIGHT {
            if self.all[slot] {
                continue;
            }
            self.rows[slot].extend_from_slice(changed);
            if self.rows[slot].len() > cap {
                self.rows[slot].clear();
                self.all[slot] = true;
            }
        }
    }

    /// Marks one inclusive contiguous row range without first materialising it in a
    /// temporary `Vec`. Hover projections produce at most two such ranges (old and new),
    /// including while `poll_session` already owns the renderer's general row scratch.
    pub fn mark_row_range(&mut self, first: u16, last: u16, grid_rows: u16) {
        if first > last {
            return;
        }
        let cap = usize::from(grid_rows);
        for slot in 0..FRAMES_IN_FLIGHT {
            if self.all[slot] {
                continue;
            }
            self.rows[slot].extend(first..=last);
            if self.rows[slot].len() > cap {
                self.rows[slot].clear();
                self.all[slot] = true;
            }
        }
    }

    /// What `slot` owes, without clearing it.
    pub fn work(&self, slot: usize) -> SlotWork {
        let slot = slot % FRAMES_IN_FLIGHT;
        if self.all[slot] {
            return SlotWork::Everything;
        }
        if !self.rows[slot].is_empty() {
            return SlotWork::Rows {
                row_info: self.row_info[slot],
            };
        }
        if self.row_info[slot] {
            return SlotWork::RowInfo;
        }
        SlotWork::None
    }

    /// Lends out a slot's row queue so it can be uploaded, leaving an empty `Vec` in its
    /// place. The caller must hand the allocation back with [`Self::restore_rows`].
    pub fn take_rows(&mut self, slot: usize) -> Vec<u16> {
        std::mem::take(&mut self.rows[slot % FRAMES_IN_FLIGHT])
    }

    /// Returns the buffer lent by [`Self::take_rows`], keeping its capacity for reuse.
    pub fn restore_rows(&mut self, slot: usize, mut rows: Vec<u16>) {
        rows.clear();
        let slot = slot % FRAMES_IN_FLIGHT;
        // A `mark_all` during the upload wins: that queue is already void.
        if self.rows[slot].is_empty() {
            self.rows[slot] = rows;
        }
    }

    /// Marks `slot` fully current.
    pub fn clear(&mut self, slot: usize) {
        let slot = slot % FRAMES_IN_FLIGHT;
        self.all[slot] = false;
        self.row_info[slot] = false;
        self.rows[slot].clear();
    }

    /// Marks only `slot`'s row metadata current.
    pub fn clear_row_info(&mut self, slot: usize) {
        self.row_info[slot % FRAMES_IN_FLIGHT] = false;
    }

    /// Queued rows across all slots. Bounded by construction; the HUD reads it.
    pub fn queued_rows(&self) -> usize {
        self.rows.iter().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID_ROWS: u16 = 40;

    /// A tracker that has already uploaded every slot once.
    fn drained() -> SlotDirty {
        let mut dirty = SlotDirty::new();
        for slot in 0..FRAMES_IN_FLIGHT {
            dirty.clear(slot);
        }
        dirty
    }

    #[test]
    fn a_fresh_tracker_owes_every_slot_everything() {
        let dirty = SlotDirty::new();
        for slot in 0..FRAMES_IN_FLIGHT {
            assert_eq!(dirty.work(slot), SlotWork::Everything);
        }
    }

    #[test]
    fn a_changed_row_is_owed_to_every_slot_separately() {
        let mut dirty = drained();
        dirty.mark_rows(&[7], GRID_ROWS);

        for slot in 0..FRAMES_IN_FLIGHT {
            assert_eq!(dirty.work(slot), SlotWork::Rows { row_info: false });
        }
        dirty.clear(0);
        assert_eq!(dirty.work(0), SlotWork::None);
        assert_eq!(
            dirty.work(1),
            SlotWork::Rows { row_info: false },
            "draining one slot must not absolve the others"
        );
    }

    #[test]
    fn a_row_range_is_queued_without_changing_slot_independence_or_bounds() {
        let mut dirty = drained();
        dirty.mark_row_range(3, 5, GRID_ROWS);
        for slot in 0..FRAMES_IN_FLIGHT {
            let rows = dirty.take_rows(slot);
            assert_eq!(rows, [3, 4, 5]);
            dirty.restore_rows(slot, rows);
        }

        dirty.mark_row_range(9, 8, GRID_ROWS);
        assert_eq!(dirty.queued_rows(), 0, "an empty range queued work");
        dirty.mark_row_range(0, GRID_ROWS, GRID_ROWS);
        for slot in 0..FRAMES_IN_FLIGHT {
            assert_eq!(dirty.work(slot), SlotWork::Everything);
        }
    }

    /// The occluded-window leak. `poll_session` runs in Suspended by design — it is what
    /// applies backpressure to the pty — but no frame is submitted, so nothing drains.
    #[test]
    fn a_slot_that_never_drains_collapses_instead_of_growing() {
        let mut dirty = drained();
        let changed: Vec<u16> = (0..GRID_ROWS).collect();

        for _ in 0..10_000 {
            dirty.mark_rows(&changed, GRID_ROWS);
        }

        assert!(
            dirty.queued_rows() <= usize::from(GRID_ROWS) * FRAMES_IN_FLIGHT,
            "queue grew to {} rows",
            dirty.queued_rows()
        );
        for slot in 0..FRAMES_IN_FLIGHT {
            assert_eq!(
                dirty.work(slot),
                SlotWork::Everything,
                "a collapsed slot must still be uploaded in full"
            );
        }
    }

    #[test]
    fn one_full_screen_of_rows_still_uses_the_row_path() {
        let mut dirty = drained();
        let changed: Vec<u16> = (0..GRID_ROWS).collect();
        dirty.mark_rows(&changed, GRID_ROWS);
        assert_eq!(dirty.work(0), SlotWork::Rows { row_info: false });
    }

    #[test]
    fn marking_everything_discards_the_queued_rows() {
        let mut dirty = drained();
        dirty.mark_rows(&[1, 2, 3], GRID_ROWS);
        dirty.mark_all();
        assert_eq!(dirty.queued_rows(), 0);
        assert_eq!(dirty.work(0), SlotWork::Everything);
    }

    #[test]
    fn row_metadata_is_tracked_apart_from_instances() {
        let mut dirty = drained();
        dirty.mark_row_info();
        assert_eq!(dirty.work(0), SlotWork::RowInfo);

        dirty.mark_rows(&[4], GRID_ROWS);
        assert_eq!(dirty.work(0), SlotWork::Rows { row_info: true });

        dirty.clear_row_info(0);
        assert_eq!(dirty.work(0), SlotWork::Rows { row_info: false });
    }

    #[test]
    fn a_lent_row_buffer_comes_back_empty_and_reusable() {
        let mut dirty = drained();
        dirty.mark_rows(&[1, 2], GRID_ROWS);
        let rows = dirty.take_rows(0);
        assert_eq!(rows, vec![1, 2]);
        assert_eq!(
            dirty.queued_rows(),
            2 * (FRAMES_IN_FLIGHT - 1),
            "every other slot still owes them"
        );

        dirty.restore_rows(0, rows);
        assert_eq!(dirty.work(0), SlotWork::None);
    }

    /// `mark_all` can land while a slot's queue is lent out. The queue is void then, and
    /// handing the old allocation back must not resurrect it.
    #[test]
    fn a_full_invalidation_during_an_upload_is_not_undone_by_the_handback() {
        let mut dirty = drained();
        dirty.mark_rows(&[5], GRID_ROWS);
        let rows = dirty.take_rows(0);
        dirty.mark_all();
        dirty.restore_rows(0, rows);
        assert_eq!(dirty.work(0), SlotWork::Everything);
        assert_eq!(dirty.queued_rows(), 0);
    }

    /// Once a slot owes everything, queuing rows for it is pure waste.
    #[test]
    fn rows_are_not_queued_for_a_slot_that_already_owes_everything() {
        let mut dirty = drained();
        dirty.mark_all();
        dirty.mark_rows(&[1, 2, 3], GRID_ROWS);
        assert_eq!(dirty.queued_rows(), 0);
    }
}
