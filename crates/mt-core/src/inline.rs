//! Inline objects: output elements that occupy whole grid rows.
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

/// How many distinct OSC 8 URIs one session interns.
///
/// Past this a link is still parsed — it just does not become clickable. That is the
/// deliberate half of the trade: the alternative is recycling ids, and a recycled id makes
/// a cell that has been on screen for an hour open **someone else's URL** on the next
/// click. A cap that stops adding is a limit; a cap that reuses is a defect.
///
/// 16 384 is chosen against `ls --hyperlink` on a large tree, which is what actually
/// produces thousands of distinct links, and costs at most ~1.3 MB of URIs — paid only by
/// a session that really opened that many, since the table starts empty.
pub const MAX_LINKS: usize = 16_384;

/// The OSC 8 URIs a session has seen, addressed by the [`LinkId`](crate::screen::LinkId)
/// its cells carry.
///
/// Interned rather than stored per cell: one URI covers every cell of the run, and
/// `ls --hyperlink` gives a whole directory listing one link per filename.
#[derive(Debug, Default, Clone)]
pub struct LinkTable {
    /// Index `n` holds the URI of id `n + 1`; id 0 is
    /// [`NO_LINK`](crate::screen::NO_LINK).
    uris: Vec<std::sync::Arc<str>>,
    /// URI → id, so a program that reopens the same link a thousand times spends one
    /// entry rather than a thousand. Without it the cap above is reached by repetition
    /// instead of by variety.
    index: std::collections::HashMap<std::sync::Arc<str>, u16>,
}

impl LinkTable {
    /// The id for `uri`, interning it on first sight. `None` once the table is full.
    pub fn intern(&mut self, uri: &str) -> Option<u16> {
        if let Some(&id) = self.index.get(uri) {
            return Some(id);
        }
        if self.uris.len() >= MAX_LINKS {
            return None;
        }
        let uri: std::sync::Arc<str> = std::sync::Arc::from(uri);
        // Ids start at 1 so that zero can mean "no link" and the lazily-zeroed id array
        // needs no second pass to initialise.
        let id = self.uris.len() as u16 + 1;
        self.uris.push(std::sync::Arc::clone(&uri));
        self.index.insert(uri, id);
        Some(id)
    }

    /// The URI behind an id, or `None` for `NO_LINK` and for anything never interned.
    #[must_use]
    pub fn uri(&self, id: u16) -> Option<&str> {
        self.uris
            .get(usize::from(id).checked_sub(1)?)
            .map(AsRef::as_ref)
    }

    /// Distinct URIs held. Zero for any session that never met an OSC 8.
    #[must_use]
    pub fn len(&self) -> usize {
        self.uris.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.uris.is_empty()
    }
}

/// A grapheme-table operation failed without changing any existing id or payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterStorageError {
    /// No further non-zero value can be represented by [`ClusterId`](crate::ClusterId).
    IdExhausted,
    /// The allocator refused capacity for a table or atomic compaction result.
    AllocationFailed,
    /// A live/history lane contained an id that was never created by its owning table.
    InvalidId,
}

impl std::fmt::Display for ClusterStorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::IdExhausted => "grapheme cluster id space exhausted",
            Self::AllocationFailed => "grapheme cluster storage allocation failed",
            Self::InvalidId => "grapheme cluster lane contains an invalid owner-local id",
        })
    }
}

impl std::error::Error for ClusterStorageError {}

/// The grapheme clusters a session's cells point at, addressed by the
/// [`ClusterId`](crate::screen::ClusterId) they carry.
///
/// [`LinkTable`]'s shape, and for [`LinkTable`]'s reason: one entry covers every cell that
/// ever shows that sequence, and a screen full of the *same* family emoji spends one
/// allocation. Four bytes a cell in a lazily-allocated parallel array is the whole per-cell
/// cost, against the twenty-four an inline `[char; 6]` would spend on every cell in the
/// grid whether or not anything is a cluster.
///
/// Completed payloads are immutable `Arc<[char]>` values. One reusable pending buffer holds
/// the cluster currently growing under the cursor; appending a scalar is amortized O(1), and
/// the buffer is indexed only when its complete text is known. The fingerprint index resolves
/// collisions by comparing complete text, so it is an acceleration structure, not an identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ClusterKey {
    fingerprint: u64,
    scalars: usize,
}

const CLUSTER_FINGERPRINT_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const CLUSTER_FINGERPRINT_PRIME: u64 = 0x0000_0100_0000_01b3;
const CLUSTER_PROBE_STEP: u64 = 0x9e37_79b9_7f4a_7c15;

#[inline]
fn extend_cluster_fingerprint(fingerprint: u64, scalar: char) -> u64 {
    (fingerprint ^ u64::from(scalar as u32)).wrapping_mul(CLUSTER_FINGERPRINT_PRIME)
}

fn cluster_fingerprint(text: &[char]) -> u64 {
    text.iter()
        .fold(CLUSTER_FINGERPRINT_OFFSET, |fingerprint, &scalar| {
            extend_cluster_fingerprint(fingerprint, scalar)
        })
}

#[derive(Debug, Default, Clone)]
pub struct ClusterTable {
    /// Index `n` holds the text of id `n + 1`; id 0 is
    /// [`NO_CLUSTER`](crate::screen::NO_CLUSTER).
    texts: Vec<std::sync::Arc<[char]>>,
    /// Fingerprint/length/probe → id. Complete text is compared before accepting a hit.
    index: std::collections::HashMap<ClusterKey, crate::screen::ClusterId>,
    /// Lazily allocated state for the one cluster currently growing. Empty text retains
    /// scratch capacity between clusters but denotes no active id.
    pending: Option<Box<PendingCluster>>,
}

#[derive(Debug, Clone)]
struct PendingCluster {
    fingerprint: u64,
    text: Vec<char>,
}

impl ClusterTable {
    /// The id for `text`, interning it on first sight.
    ///
    /// One hash probe on the hot path; the allocation happens **only on first sight of
    /// that cluster's text** and never again.
    pub fn intern(
        &mut self,
        text: &[char],
    ) -> Result<crate::screen::ClusterId, ClusterStorageError> {
        if self.pending_id() != crate::screen::NO_CLUSTER {
            return Err(ClusterStorageError::InvalidId);
        }
        let fingerprint = cluster_fingerprint(text);
        let (found, key) = self.lookup(text, fingerprint)?;
        if let Some(id) = found {
            return Ok(id);
        }
        let id = self
            .texts
            .len()
            .checked_add(1)
            .and_then(|id| crate::screen::ClusterId::try_from(id).ok())
            .ok_or(ClusterStorageError::IdExhausted)?;
        self.texts
            .try_reserve(1)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        self.index
            .try_reserve(1)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        let text: std::sync::Arc<[char]> = std::sync::Arc::from(text);
        // Ids start at 1 so that zero can mean "not a cluster" and the lazily-zeroed id
        // array needs no second pass to initialise — `NO_LINK`'s trick, same reason.
        self.texts.push(text);
        self.index.insert(key, id);
        Ok(id)
    }

    fn lookup(
        &self,
        text: &[char],
        fingerprint: u64,
    ) -> Result<(Option<crate::screen::ClusterId>, ClusterKey), ClusterStorageError> {
        for probe in 0..=u32::MAX {
            let key = ClusterKey {
                fingerprint: fingerprint
                    .wrapping_add(u64::from(probe).wrapping_mul(CLUSTER_PROBE_STEP)),
                scalars: text.len(),
            };
            let Some(&id) = self.index.get(&key) else {
                return Ok((None, key));
            };
            if self
                .texts
                .get(
                    usize::try_from(id)
                        .ok()
                        .and_then(|id| id.checked_sub(1))
                        .ok_or(ClusterStorageError::InvalidId)?,
                )
                .is_some_and(|candidate| candidate.as_ref() == text)
            {
                return Ok((Some(id), key));
            }
        }
        Err(ClusterStorageError::IdExhausted)
    }

    pub(crate) fn start_pending(
        &mut self,
        text: &[char],
    ) -> Result<crate::screen::ClusterId, ClusterStorageError> {
        if self.pending_id() != crate::screen::NO_CLUSTER {
            return Err(ClusterStorageError::InvalidId);
        }
        let id = self
            .texts
            .len()
            .checked_add(1)
            .and_then(|id| crate::screen::ClusterId::try_from(id).ok())
            .ok_or(ClusterStorageError::IdExhausted)?;
        let pending = self.pending.get_or_insert_with(|| {
            Box::new(PendingCluster {
                fingerprint: CLUSTER_FINGERPRINT_OFFSET,
                text: Vec::new(),
            })
        });
        pending
            .text
            .try_reserve(text.len())
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        pending.text.clear();
        pending.text.extend_from_slice(text);
        pending.fingerprint = cluster_fingerprint(text);
        Ok(id)
    }

    pub(crate) fn resume_pending(
        &mut self,
        id: crate::screen::ClusterId,
        scalar: char,
    ) -> Result<crate::screen::ClusterId, ClusterStorageError> {
        if self.pending_id() != crate::screen::NO_CLUSTER {
            return Err(ClusterStorageError::InvalidId);
        }
        let source_index = usize::try_from(id)
            .ok()
            .and_then(|id| id.checked_sub(1))
            .ok_or(ClusterStorageError::InvalidId)?;
        let source = self
            .texts
            .get(source_index)
            .ok_or(ClusterStorageError::InvalidId)?;
        let pending_id = self
            .texts
            .len()
            .checked_add(1)
            .and_then(|id| crate::screen::ClusterId::try_from(id).ok())
            .ok_or(ClusterStorageError::IdExhausted)?;
        let pending = self.pending.get_or_insert_with(|| {
            Box::new(PendingCluster {
                fingerprint: CLUSTER_FINGERPRINT_OFFSET,
                text: Vec::new(),
            })
        });
        pending
            .text
            .try_reserve(source.len().saturating_add(1))
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        pending.text.clear();
        pending.text.extend_from_slice(source);
        pending.text.push(scalar);
        pending.fingerprint = extend_cluster_fingerprint(cluster_fingerprint(source), scalar);

        let pending = self.pending.as_ref().expect("active pending cluster");
        if let Some(existing) = self.lookup(&pending.text, pending.fingerprint)?.0 {
            self.pending
                .as_mut()
                .expect("active pending cluster")
                .text
                .clear();
            return Ok(existing);
        }
        Ok(pending_id)
    }

    pub(crate) fn append_pending(
        &mut self,
        scalar: char,
    ) -> Result<crate::screen::ClusterId, ClusterStorageError> {
        let pending_id = self.pending_id();
        if pending_id == crate::screen::NO_CLUSTER {
            return Err(ClusterStorageError::InvalidId);
        }
        let pending = self.pending.as_mut().expect("active pending cluster");
        pending
            .text
            .try_reserve(1)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        pending.text.push(scalar);
        pending.fingerprint = extend_cluster_fingerprint(pending.fingerprint, scalar);
        let pending = self.pending.as_ref().expect("active pending cluster");
        if let Some(id) = self.lookup(&pending.text, pending.fingerprint)?.0 {
            self.pending
                .as_mut()
                .expect("active pending cluster")
                .text
                .clear();
            return Ok(id);
        }
        Ok(pending_id)
    }

    pub(crate) fn finish_pending(
        &mut self,
    ) -> Result<Option<(crate::screen::ClusterId, crate::screen::ClusterId)>, ClusterStorageError>
    {
        let old_id = self.pending_id();
        if old_id == crate::screen::NO_CLUSTER {
            return Ok(None);
        }
        let pending = self.pending.as_ref().expect("active pending cluster");
        let (found, key) = self.lookup(&pending.text, pending.fingerprint)?;
        if let Some(id) = found {
            self.pending
                .as_mut()
                .expect("active pending cluster")
                .text
                .clear();
            return Ok(Some((old_id, id)));
        }
        self.texts
            .try_reserve(1)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        self.index
            .try_reserve(1)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        let text: std::sync::Arc<[char]> = std::sync::Arc::from(
            self.pending
                .as_ref()
                .expect("active pending cluster")
                .text
                .as_slice(),
        );
        self.texts.push(text);
        self.index.insert(key, old_id);
        self.pending
            .as_mut()
            .expect("active pending cluster")
            .text
            .clear();
        Ok(Some((old_id, old_id)))
    }

    pub(crate) fn discard_pending(&mut self) {
        if let Some(pending) = self.pending.as_mut() {
            pending.text.clear();
        }
    }

    #[must_use]
    pub(crate) fn pending_id(&self) -> crate::screen::ClusterId {
        self.pending
            .as_ref()
            .filter(|pending| !pending.text.is_empty())
            .and_then(|_| crate::screen::ClusterId::try_from(self.texts.len() + 1).ok())
            .unwrap_or(crate::screen::NO_CLUSTER)
    }

    /// The scalars behind an id, or `None` for `NO_CLUSTER` and for anything never
    /// interned.
    #[must_use]
    pub fn text(&self, id: crate::screen::ClusterId) -> Option<&[char]> {
        if id != crate::screen::NO_CLUSTER && id == self.pending_id() {
            return self.pending.as_ref().map(|pending| pending.text.as_slice());
        }
        self.texts
            .get(usize::try_from(id).ok()?.checked_sub(1)?)
            .map(AsRef::as_ref)
    }

    /// Distinct clusters held. Zero for any session that never printed one — the number
    /// the RAM guard reads.
    #[must_use]
    pub fn len(&self) -> usize {
        self.texts.len() + usize::from(self.pending_id() != crate::screen::NO_CLUSTER)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.pending_id() == crate::screen::NO_CLUSTER
    }

    /// Bytes of scalar payload, excluding table/index/allocator headers.
    #[must_use]
    pub fn payload_bytes(&self) -> usize {
        self.texts
            .iter()
            .map(|text| text.len() * std::mem::size_of::<char>())
            .sum::<usize>()
            + self.pending.as_ref().map_or(0, |pending| {
                pending.text.len() * std::mem::size_of::<char>()
            })
    }

    /// Rebuilds only entries marked live and returns old-id → new-id remapping.
    ///
    /// Every fallible allocation completes before the caller installs either result, so
    /// a failure leaves the owner on one coherent generation of ids.
    pub(crate) fn compacted(
        &self,
        live: &[bool],
    ) -> Result<(Self, Vec<crate::screen::ClusterId>), ClusterStorageError> {
        if self.pending_id() != crate::screen::NO_CLUSTER || live.len() != self.texts.len() {
            return Err(ClusterStorageError::InvalidId);
        }
        let live_count = live.iter().filter(|&&entry| entry).count();
        let mut compacted = Self::default();
        compacted
            .texts
            .try_reserve_exact(live_count)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        compacted
            .index
            .try_reserve(live_count)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        let mut remap = Vec::new();
        remap
            .try_reserve_exact(self.texts.len() + 1)
            .map_err(|_| ClusterStorageError::AllocationFailed)?;
        remap.resize(self.texts.len() + 1, crate::screen::NO_CLUSTER);

        for (old_index, text) in self.texts.iter().enumerate() {
            if !live[old_index] {
                continue;
            }
            let new_id = crate::screen::ClusterId::try_from(compacted.texts.len() + 1)
                .map_err(|_| ClusterStorageError::IdExhausted)?;
            let fingerprint = cluster_fingerprint(text);
            let (_, key) = compacted.lookup(text, fingerprint)?;
            compacted.texts.push(std::sync::Arc::clone(text));
            compacted.index.insert(key, new_id);
            remap[old_index + 1] = new_id;
        }
        Ok((compacted, remap))
    }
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
            && self
                .entries
                .binary_search_by_key(&line, |&(at, _)| at)
                .is_err()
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
        self.entries
            .get(usize::from(index))
            .map(|(_, object)| object)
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

        assert_eq!(
            table.at(100).map(|(i, _)| table.get(i).unwrap().kind),
            Some(2)
        );
        assert_eq!(
            table.at(200).map(|(i, _)| table.get(i).unwrap().kind),
            Some(3)
        );
        assert_eq!(
            table.at(300).map(|(i, _)| table.get(i).unwrap().kind),
            Some(1)
        );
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
        assert_eq!(
            table.len(),
            2,
            "its last row is still at or past the boundary"
        );

        table.trim_before(14);
        assert_eq!(table.len(), 1);
        assert!(table.at(50).is_some());
    }
}
