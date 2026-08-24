//! Isolated storage prototypes for the D003 design gate.
//!
//! Nothing in this file is a candidate production implementation. The point is to make
//! representation size, losslessness, and ownership transitions executable before S061
//! changes the shared cell/storage paths.

use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::sync::{Arc, Weak};

const COMMON_CELLS: usize = 10_000;
const INLINE_UTF8_BYTES: usize = 15;
const LONG_EXTENDS: usize = 4_096;
const LONG_REPETITIONS: usize = 128;
const NO_CLUSTER: u32 = 0;

/// Mirrors the production cell's three packed words without importing its private type.
#[repr(C)]
struct CommonCellPrototype {
    words: [u32; 3],
}

/// Alternative A: a lazy side lane whose populated slots inline common UTF-8 clusters and
/// own an `Arc<str>` only when the cluster exceeds the inline budget.
#[derive(Clone, Debug, PartialEq, Eq)]
enum InlineSpill {
    Inline {
        len: u8,
        bytes: [u8; INLINE_UTF8_BYTES],
    },
    Spill(Arc<str>),
}

impl InlineSpill {
    fn new(text: &str) -> Self {
        if text.len() <= INLINE_UTF8_BYTES {
            let mut bytes = [0; INLINE_UTF8_BYTES];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            Self::Inline {
                len: text.len() as u8,
                bytes,
            }
        } else {
            Self::Spill(Arc::from(text))
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::Inline { len, bytes } => {
                std::str::from_utf8(&bytes[..usize::from(*len)]).expect("stored valid UTF-8")
            }
            Self::Spill(text) => text,
        }
    }

    fn payload_bytes(&self) -> usize {
        match self {
            Self::Inline { .. } => 0,
            Self::Spill(text) => text.len(),
        }
    }
}

/// Alternative B: compact cell-relative ids into an owner-local, interned arena.
/// Entry zero is reserved so a zero-filled lazy lane means "ordinary scalar cell".
#[derive(Clone, Debug, Default)]
struct ArenaTable {
    entries: Vec<Arc<str>>,
    index: HashMap<Arc<str>, u32>,
}

impl ArenaTable {
    fn intern(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.index.get(text) {
            return id;
        }
        let owned: Arc<str> = Arc::from(text);
        let id = u32::try_from(self.entries.len() + 1).expect("prototype table fits u32");
        self.entries.push(Arc::clone(&owned));
        self.index.insert(owned, id);
        id
    }

    fn resolve(&self, id: u32) -> Option<&str> {
        self.entries
            .get(usize::try_from(id).ok()?.checked_sub(1)?)
            .map(AsRef::as_ref)
    }

    fn payload_bytes(&self) -> usize {
        self.entries.iter().map(|text| text.len()).sum()
    }
}

/// Alternative C: cells own their cluster through `Arc<str>` and a session-local weak
/// interner only discovers sharing. Dead cells therefore release payload even if the
/// interner has not swept its weak bucket yet.
#[derive(Debug, Default)]
struct WeakInterner {
    buckets: HashMap<u64, Vec<Weak<str>>>,
}

impl WeakInterner {
    fn intern(&mut self, text: &str) -> Arc<str> {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let bucket = self.buckets.entry(hasher.finish()).or_default();
        bucket.retain(|candidate| candidate.strong_count() != 0);
        if let Some(existing) = bucket
            .iter()
            .filter_map(Weak::upgrade)
            .find(|candidate| candidate.as_ref() == text)
        {
            return existing;
        }
        let owned: Arc<str> = Arc::from(text);
        bucket.push(Arc::downgrade(&owned));
        owned
    }

    fn live_payloads(&self) -> Vec<Arc<str>> {
        self.buckets
            .values()
            .flat_map(|bucket| bucket.iter().filter_map(Weak::upgrade))
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
struct OwnedScreen<T> {
    live: Vec<Option<T>>,
    history: Vec<Vec<Option<T>>>,
}

impl<T> OwnedScreen<T> {
    fn with_cols(cols: usize) -> Self {
        Self {
            live: std::iter::repeat_with(|| None).take(cols).collect(),
            history: Vec::new(),
        }
    }

    fn overwrite(&mut self, col: usize, value: Option<T>) {
        self.live[col] = value;
    }

    fn scroll_to_history(&mut self) {
        let replacement = std::iter::repeat_with(|| None)
            .take(self.live.len())
            .collect();
        self.history
            .push(std::mem::replace(&mut self.live, replacement));
    }

    fn clear_live(&mut self) {
        self.live.iter_mut().for_each(|slot| *slot = None);
    }

    fn reflow_live(&mut self, origins: &[usize])
    where
        T: Clone,
    {
        self.live = origins
            .iter()
            .map(|&source| self.live[source].clone())
            .collect();
    }
}

#[derive(Clone, Debug)]
struct ArenaScreen {
    table: ArenaTable,
    live: Vec<u32>,
    history: Vec<Vec<u32>>,
}

impl ArenaScreen {
    fn with_cols(cols: usize) -> Self {
        Self {
            table: ArenaTable::default(),
            live: vec![NO_CLUSTER; cols],
            history: Vec::new(),
        }
    }

    fn put(&mut self, col: usize, text: &str) {
        self.live[col] = self.table.intern(text);
    }

    fn overwrite(&mut self, col: usize, text: &str) {
        self.put(col, text);
    }

    fn scroll_to_history(&mut self) {
        let replacement = vec![NO_CLUSTER; self.live.len()];
        self.history
            .push(std::mem::replace(&mut self.live, replacement));
    }

    fn clear_live(&mut self) {
        self.live.fill(NO_CLUSTER);
    }

    fn reflow_live(&mut self, origins: &[usize]) {
        self.live = origins.iter().map(|&source| self.live[source]).collect();
    }

    fn snapshot_live(&self) -> Vec<Option<String>> {
        self.live
            .iter()
            .map(|&id| self.table.resolve(id).map(str::to_owned))
            .collect()
    }

    fn snapshot_history(&self) -> Vec<Vec<Option<String>>> {
        self.history
            .iter()
            .map(|row| {
                row.iter()
                    .map(|&id| self.table.resolve(id).map(str::to_owned))
                    .collect()
            })
            .collect()
    }

    /// Reclaims unreachable payload at an explicit cold-path boundary. The remap scans
    /// owner-local ids only; no id is exposed while the old table is being replaced.
    fn compact(&mut self) {
        let old = std::mem::take(&mut self.table);
        fn remap(row: &mut [u32], old: &ArenaTable, new: &mut ArenaTable) {
            for id in row {
                if *id != NO_CLUSTER {
                    *id = new.intern(old.resolve(*id).expect("owner-local id must resolve"));
                }
            }
        }
        remap(&mut self.live, &old, &mut self.table);
        for row in &mut self.history {
            remap(row, &old, &mut self.table);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Measurement {
    case: &'static str,
    representation: &'static str,
    cells: usize,
    base_cell_bytes: usize,
    lazy_slot_bytes: usize,
    side_bytes: usize,
    payload_bytes: usize,
    payload_allocations: usize,
    retained_after_clear: usize,
}

impl Measurement {
    fn tsv(self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.case,
            self.representation,
            self.cells,
            self.base_cell_bytes,
            self.lazy_slot_bytes,
            self.side_bytes,
            self.payload_bytes,
            self.payload_allocations,
            self.retained_after_clear,
        )
    }
}

fn long_cluster() -> String {
    let mut cluster = String::from("x");
    cluster.extend(std::iter::repeat_n('\u{0301}', LONG_EXTENDS));
    cluster
}

fn inline_measurement(case: &'static str, cells: usize, text: Option<&str>) -> Measurement {
    let mut lane: Vec<Option<InlineSpill>> = Vec::new();
    if let Some(text) = text {
        lane = (0..cells).map(|_| Some(InlineSpill::new(text))).collect();
    }
    let payload_bytes = lane.iter().flatten().map(InlineSpill::payload_bytes).sum();
    let payload_allocations = lane
        .iter()
        .flatten()
        .filter(|value| matches!(value, InlineSpill::Spill(_)))
        .count();
    lane.clear();
    Measurement {
        case,
        representation: "inline-spill",
        cells,
        base_cell_bytes: size_of::<CommonCellPrototype>(),
        lazy_slot_bytes: size_of::<Option<InlineSpill>>(),
        side_bytes: if text.is_some() {
            cells * size_of::<Option<InlineSpill>>()
        } else {
            0
        },
        payload_bytes,
        payload_allocations,
        retained_after_clear: 0,
    }
}

fn arena_measurement(case: &'static str, cells: usize, text: Option<&str>) -> Measurement {
    let mut table = ArenaTable::default();
    let mut lane = Vec::new();
    if let Some(text) = text {
        lane = (0..cells).map(|_| table.intern(text)).collect();
    }
    let payload_bytes = table.payload_bytes();
    let payload_allocations = table.entries.len();
    lane.clear();
    Measurement {
        case,
        representation: "arena-table",
        cells,
        base_cell_bytes: size_of::<CommonCellPrototype>(),
        lazy_slot_bytes: size_of::<u32>(),
        side_bytes: if text.is_some() {
            cells * size_of::<u32>()
        } else {
            0
        },
        payload_bytes,
        payload_allocations,
        retained_after_clear: table.payload_bytes(),
    }
}

fn interned_measurement(case: &'static str, cells: usize, text: Option<&str>) -> Measurement {
    let mut interner = WeakInterner::default();
    let mut lane: Vec<Option<Arc<str>>> = Vec::new();
    if let Some(text) = text {
        lane = (0..cells).map(|_| Some(interner.intern(text))).collect();
    }
    let live = interner.live_payloads();
    let payload_bytes = live.iter().map(|value| value.len()).sum();
    let payload_allocations = live.len();
    drop(live);
    lane.clear();
    Measurement {
        case,
        representation: "owned-interned",
        cells,
        base_cell_bytes: size_of::<CommonCellPrototype>(),
        lazy_slot_bytes: size_of::<Option<Arc<str>>>(),
        side_bytes: if text.is_some() {
            cells * size_of::<Option<Arc<str>>>()
        } else {
            0
        },
        payload_bytes,
        payload_allocations,
        retained_after_clear: interner
            .live_payloads()
            .iter()
            .map(|value| value.len())
            .sum(),
    }
}

fn measurements() -> Vec<Measurement> {
    let common = "e\u{0301}";
    let long = long_cluster();
    let cases = [
        ("ascii-10000", COMMON_CELLS, None),
        ("common-egc-10000", COMMON_CELLS, Some(common)),
        ("long-egc-1", 1, Some(long.as_str())),
        ("long-egc-128", LONG_REPETITIONS, Some(long.as_str())),
    ];
    let mut rows = Vec::new();
    for (case, cells, text) in cases {
        rows.push(inline_measurement(case, cells, text));
        rows.push(arena_measurement(case, cells, text));
        rows.push(interned_measurement(case, cells, text));
    }
    rows
}

fn snapshot_owned<T>(screen: &OwnedScreen<T>, text: impl Fn(&T) -> &str) -> Vec<Option<String>> {
    screen
        .live
        .iter()
        .map(|slot| slot.as_ref().map(|value| text(value).to_owned()))
        .collect()
}

#[test]
fn deterministic_measurements_match_the_review_fixture() {
    assert_eq!(size_of::<usize>(), 8, "fixture records the 64-bit target");
    let rows = measurements()
        .into_iter()
        .map(Measurement::tsv)
        .collect::<Vec<_>>()
        .join("\n");
    let actual = format!(
        "case\trepresentation\tcells\tbase_cell_bytes\tlazy_slot_bytes\tside_bytes\t\
         payload_bytes\tpayload_allocations\tretained_payload_after_lane_clear_bytes\n{rows}"
    );
    let expected =
        include_str!("corpus/design/grapheme-storage/measurements.tsv").trim_end_matches('\n');
    assert_eq!(actual, expected);
    println!("{actual}");
}

#[test]
fn inline_spill_is_lossless_and_self_owning_through_every_lifetime_edge() {
    let long = long_cluster();
    assert_eq!(long.chars().count(), LONG_EXTENDS + 1);
    assert_eq!(long.len(), LONG_EXTENDS * '\u{0301}'.len_utf8() + 1);

    let mut primary = OwnedScreen::with_cols(3);
    primary.overwrite(0, Some(InlineSpill::new(&long)));
    primary.overwrite(1, Some(InlineSpill::new("e\u{0301}")));

    let cloned = primary.clone();
    primary.overwrite(0, Some(InlineSpill::new("replacement")));
    assert_eq!(
        cloned.live[0].as_ref().map(InlineSpill::text),
        Some(long.as_str())
    );

    primary.reflow_live(&[1, 2, 0]);
    assert_eq!(
        primary.live[0].as_ref().map(InlineSpill::text),
        Some("e\u{0301}")
    );
    primary.scroll_to_history();
    primary.clear_live();
    assert_eq!(
        primary.history[0][2].as_ref().map(InlineSpill::text),
        Some("replacement")
    );

    let mut alternate = OwnedScreen::with_cols(1);
    alternate.overwrite(0, Some(InlineSpill::new("alternate\u{0301}")));
    assert_eq!(
        snapshot_owned(&alternate, InlineSpill::text),
        vec![Some("alternate\u{0301}".to_owned())]
    );
    assert_eq!(
        cloned.live[0].as_ref().map(InlineSpill::text),
        Some(long.as_str()),
        "alternate ownership must not invalidate the parked primary"
    );
}

#[test]
fn arena_ids_require_their_owner_and_retain_overwritten_payload() {
    let long = long_cluster();
    let mut primary = ArenaScreen::with_cols(3);
    primary.put(0, &long);
    primary.put(1, "e\u{0301}");
    let cloned = primary.clone();

    primary.overwrite(0, "replacement");
    assert_eq!(cloned.snapshot_live()[0].as_deref(), Some(long.as_str()));
    primary.reflow_live(&[1, 2, 0]);
    primary.scroll_to_history();
    primary.clear_live();
    assert_eq!(
        primary.snapshot_history()[0][2].as_deref(),
        Some("replacement")
    );
    assert!(
        primary.table.payload_bytes() >= long.len(),
        "overwrite and clear cannot reclaim while an owner-local id may survive in history"
    );
    primary.compact();
    assert_eq!(
        primary.table.payload_bytes(),
        "e\u{0301}".len() + "replacement".len(),
        "cold-path compaction keeps only payload reachable from live/history ids"
    );
    primary.history.clear();
    primary.compact();
    assert_eq!(primary.table.payload_bytes(), 0);

    let primary_first_id = cloned.live[0];
    let mut alternate = ArenaScreen::with_cols(1);
    alternate.put(0, "alternate\u{0301}");
    assert_eq!(primary_first_id, alternate.live[0]);
    assert_ne!(
        cloned.table.resolve(primary_first_id),
        alternate.table.resolve(primary_first_id),
        "equal numeric ids alias different text, so no id may cross a screen/table boundary"
    );
}

#[test]
fn owned_interned_values_share_but_release_without_table_lifetime() {
    let long = long_cluster();
    let mut interner = WeakInterner::default();
    let first = interner.intern(&long);
    let second = interner.intern(&long);
    assert!(Arc::ptr_eq(&first, &second));

    let mut primary = OwnedScreen::with_cols(3);
    primary.overwrite(0, Some(first));
    primary.overwrite(1, Some(second));
    let cloned = primary.clone();
    primary.overwrite(0, Some(interner.intern("replacement")));
    assert_eq!(cloned.live[0].as_deref(), Some(long.as_str()));

    primary.reflow_live(&[1, 2, 0]);
    primary.scroll_to_history();
    primary.clear_live();
    assert_eq!(primary.history[0][2].as_deref(), Some("replacement"));

    let mut alternate = OwnedScreen::with_cols(1);
    alternate.overwrite(0, Some(interner.intern("alternate\u{0301}")));
    assert_eq!(
        snapshot_owned(&alternate, |text: &Arc<str>| text),
        vec![Some("alternate\u{0301}".to_owned())]
    );

    drop(primary);
    drop(alternate);
    drop(cloned);
    assert!(
        interner.live_payloads().is_empty(),
        "weak interning must not extend cell/history/alternate lifetime"
    );
}

#[test]
fn snapshot_conversion_owns_complete_utf8_for_all_representations() {
    let long = long_cluster();

    let inline = InlineSpill::new(&long);
    let inline_snapshot = inline.text().to_owned();

    let mut arena = ArenaTable::default();
    let arena_id = arena.intern(&long);
    let arena_snapshot = arena.resolve(arena_id).expect("inserted id").to_owned();

    let mut interner = WeakInterner::default();
    let interned = interner.intern(&long);
    let interned_snapshot = interned.to_string();

    drop(inline);
    drop(arena);
    drop(interned);
    assert_eq!(inline_snapshot, long);
    assert_eq!(arena_snapshot, long);
    assert_eq!(interned_snapshot, long);
}
