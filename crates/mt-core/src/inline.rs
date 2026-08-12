//! Inline objects: output elements that occupy whole grid rows (OUTPUT_ELEMENTS §5).
//!
//! An object is **not** a run of text lines. It reserves N rows and owns their
//! drawing, but those rows are real grid rows: they scroll, fold and reflow with
//! everything else, and they belong to the OSC 133 block that produced them.
//!
//! Keyed by **absolute line**, following [`SemanticPoint`](crate::SemanticPoint)'s
//! precedent rather than a parallel per-row vector. The live screen is a flat
//! `Vec<Cell>` with no per-line struct to hang a field on, and an object has to survive
//! scrollback trimming — a screen-row-indexed table would not.

/// Which element an object draws. The string ids `ui` uses map onto these.
pub type ElementId = u16;

/// Objects kept at once. Bounded like `SemanticTracker`'s blocks, and sized to the 11
/// bits `RowInfo.packed` reserves for the index.
pub const MAX_OBJECTS: usize = 2048;

/// Rows one object may reserve. Sized to the 4 bits `RowInfo.packed` reserves for the
/// sub-line. §5 uses 8 for every element in the catalogue.
pub const MAX_OBJECT_ROWS: usize = 16;

// Compile-time, not a test: these bounds are what let the tag fit `RowInfo.packed`,
// and a violation should refuse to build rather than fail a run.
const _: () = assert!(MAX_OBJECTS <= 1 << 11, "the object index has 11 bits");
const _: () = assert!(MAX_OBJECT_ROWS <= 1 << 4, "the sub-line has 4 bits");

/// One inline object. The payload lives with the element that draws it; what the model
/// needs to know is only where it starts and how tall it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineObject {
    pub kind: ElementId,
    pub rows: u8,
}

/// The objects a session has placed, sorted by their anchor line.
///
/// Lookup is once per visible row per rebuild, so it binary-searches; insertion is rare
/// by comparison and pays the shift to keep the order.
#[derive(Debug, Default)]
pub struct ObjectTable {
    entries: Vec<(u64, InlineObject)>,
}

impl ObjectTable {
    /// Anchors `object` at absolute line `line`, replacing any object already anchored
    /// there. Returns its index.
    ///
    /// Past [`MAX_OBJECTS`] the oldest anchor is dropped, so a long session cannot grow
    /// this without bound.
    pub fn insert(&mut self, line: u64, object: InlineObject) -> u16 {
        let object = InlineObject {
            rows: object.rows.min(MAX_OBJECT_ROWS as u8),
            ..object
        };
        // Room is made *before* the insert, so the index handed back is a position in the
        // table as it will stand. Evicting afterwards can drop the entry just added — and
        // the index arithmetic that followed then underflowed on an anchor older than
        // everything already there.
        if self.entries.len() >= MAX_OBJECTS
            && self.entries.binary_search_by_key(&line, |&(at, _)| at).is_err()
        {
            self.entries.remove(0);
        }
        match self.entries.binary_search_by_key(&line, |&(at, _)| at) {
            Ok(index) => {
                self.entries[index].1 = object;
                index as u16
            }
            Err(index) => {
                self.entries.insert(index, (line, object));
                index as u16
            }
        }
    }

    /// The object covering absolute line `line`, as `(index, sub_line)`.
    ///
    /// The index is a position in *this* table, valid for as long as the table is not
    /// mutated — which is the frame that read it.
    pub fn at(&self, line: u64) -> Option<(u16, u8)> {
        // The candidate is the last anchor at or before `line`.
        let index = match self.entries.binary_search_by_key(&line, |&(at, _)| at) {
            Ok(index) => index,
            Err(0) => return None,
            Err(index) => index - 1,
        };
        let (anchor, object) = self.entries[index];
        let offset = line - anchor;
        (offset < u64::from(object.rows)).then_some((index as u16, offset as u8))
    }

    pub fn get(&self, index: u16) -> Option<&InlineObject> {
        self.entries.get(usize::from(index)).map(|(_, object)| object)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drops objects that have fallen entirely out of history.
    ///
    /// An object survives while any of its rows is at or past `line` — it is gone only
    /// once its **last** row is below the boundary, or a partly-scrolled object would
    /// vanish while still on screen.
    pub fn trim_before(&mut self, line: u64) {
        self.entries
            .retain(|&(at, object)| at + u64::from(object.rows).saturating_sub(1) >= line);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Moves every anchor to where the rewrap put its line.
    ///
    /// A narrowing can land two anchors on the same line, so the table is re-sorted and
    /// deduplicated rather than assumed to have stayed ordered — everything else here
    /// binary-searches it.
    pub fn remap(&mut self, map: &crate::ReflowMap) {
        for (line, _) in &mut self.entries {
            *line = map.point(*line, 0).0;
        }
        self.entries.sort_by_key(|&(line, _)| line);
        self.entries.dedup_by_key(|&mut (line, _)| line);
    }
}

/// The packed row tag for absolute `line`, or 0 when no object covers it.
#[inline]
pub fn row_tag_for(table: &ObjectTable, line: u64) -> u16 {
    match table.at(line) {
        Some((index, sub_line)) => crate::source::row_object::pack(index, sub_line),
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(kind: ElementId, rows: u8) -> InlineObject {
        InlineObject { kind, rows }
    }

    /// An object occupies whole rows, so scrollback, reflow, folding and block
    /// navigation treat it like any other output.
    #[test]
    fn an_object_covers_exactly_the_rows_it_reserved() {
        let mut table = ObjectTable::default();
        table.insert(100, obj(7, 3));

        assert_eq!(table.at(99), None, "the line before the anchor");
        assert_eq!(table.at(100), Some((0, 0)));
        assert_eq!(table.at(101), Some((0, 1)));
        assert_eq!(table.at(102), Some((0, 2)));
        assert_eq!(table.at(103), None, "one past the last reserved row");
    }

    /// Lookup is per row per frame, so it binary-searches rather than scanning — and
    /// that only works if the table stays sorted however it was filled.
    #[test]
    fn the_table_stays_sorted_whatever_order_it_is_filled_in() {
        let mut table = ObjectTable::default();
        table.insert(300, obj(1, 1));
        table.insert(100, obj(2, 1));
        table.insert(200, obj(3, 1));

        assert_eq!(table.at(100).map(|(i, _)| table.get(i).unwrap().kind), Some(2));
        assert_eq!(table.at(200).map(|(i, _)| table.get(i).unwrap().kind), Some(3));
        assert_eq!(table.at(300).map(|(i, _)| table.get(i).unwrap().kind), Some(1));
    }

    /// Re-anchoring at a line that already has an object replaces it rather than
    /// stacking two objects on the same rows.
    #[test]
    fn inserting_at_an_occupied_line_replaces() {
        let mut table = ObjectTable::default();
        table.insert(100, obj(1, 2));
        table.insert(100, obj(9, 4));

        assert_eq!(table.len(), 1);
        let (index, _) = table.at(103).expect("the replacement is four rows tall");
        assert_eq!(table.get(index).unwrap().kind, 9);
    }

    /// Bounded like `SemanticTracker`'s blocks: a long session must not grow this
    /// forever, and the index has to stay inside the 11 bits `RowInfo` gives it.
    #[test]
    fn the_table_is_bounded_and_drops_the_oldest() {
        let mut table = ObjectTable::default();
        for line in 0..(MAX_OBJECTS as u64 + 10) {
            table.insert(line * 2, obj(1, 1));
        }
        assert_eq!(table.len(), MAX_OBJECTS);
        assert_eq!(table.at(0), None, "the oldest anchors were dropped");
        assert!(table.at((MAX_OBJECTS as u64 + 9) * 2).is_some());
    }

    /// An anchor older than everything in a full table used to compute `index - 1` from
    /// index 0 and underflow. Anchors are monotonic in a live session, so this is a
    /// latent path rather than an observed crash — which is exactly the kind that only
    /// ever fires in someone else's release build.
    #[test]
    fn a_full_table_accepts_an_anchor_older_than_all_of_them() {
        let mut table = ObjectTable::default();
        for line in 1..=(MAX_OBJECTS as u64) {
            table.insert(line * 2, obj(1, 1));
        }
        assert_eq!(table.len(), MAX_OBJECTS);

        let index = table.insert(0, obj(9, 1));
        assert_eq!(table.len(), MAX_OBJECTS, "the table grew past its bound");
        assert_eq!(index, 0, "the new anchor is the oldest, so it sits first");
        assert_eq!(
            table.get(index).map(|o| o.kind),
            Some(9),
            "the returned index names some other object"
        );
    }

    /// Scrollback trimming drops what has fallen off the top. An object is gone only
    /// once its **last** row is below the boundary.
    #[test]
    fn trimming_keeps_an_object_still_partly_in_history() {
        let mut table = ObjectTable::default();
        table.insert(10, obj(1, 4)); // covers 10..=13
        table.insert(50, obj(2, 1));

        table.trim_before(13);
        assert_eq!(table.len(), 2, "its last row is still at or past the boundary");

        table.trim_before(14);
        assert_eq!(table.len(), 1);
        assert!(table.at(50).is_some());
    }

}
