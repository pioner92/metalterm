//! Pure stable-identity model for tabs owned by one terminal window.
//!
//! AppKit views and terminal sessions live in `window_background`; this module contains
//! only the order/selection transaction rules so drag, close and async callbacks never
//! address a tab through a mutable array index.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const TAB_LINK_PREFIX: &str = "metalterm://tab/";
pub(crate) const TAB_DEEP_LINK_LEN: usize = TAB_LINK_PREFIX.len() + 16;
const TAB_ID_LIMIT: u64 = (1_u64 << 62) - 1;
// Keep half of the accepted range in reserve so even the largest random seed has
// more than two quintillion sequential IDs available before exhaustion.
const TAB_ID_SEED_MASK: u64 = (1_u64 << 61) - 1;

static NEXT_TAB_ID: OnceLock<AtomicU64> = OnceLock::new();

unsafe extern "C" {
    fn arc4random() -> u32;
}

fn random_start() -> u64 {
    // The high bit stays clear because AppKit menu tags are signed `NSInteger`s. A random
    // 61-bit starting point makes links from an earlier process practically incapable of
    // aliasing a new tab after relaunch, while an atomic sequence gives exact uniqueness
    // and cache-friendly IDs within this process.
    let random = unsafe { (u64::from(arc4random()) << 32) | u64::from(arc4random()) };
    tab_id_seed(random)
}

const fn tab_id_seed(random: u64) -> u64 {
    let seed = random & TAB_ID_SEED_MASK;
    if seed == 0 { 1 } else { seed }
}

const fn next_tab_id(id: u64) -> Option<u64> {
    if id <= TAB_ID_LIMIT {
        Some(id + 1)
    } else {
        None
    }
}

fn allocate_tab_id() -> u64 {
    NEXT_TAB_ID
        .get_or_init(|| AtomicU64::new(random_start()))
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, next_tab_id)
        .expect("tab id space exhausted")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TabId(u64);

impl TabId {
    #[must_use]
    pub(crate) const fn raw(self) -> u64 {
        self.0
    }

    #[must_use]
    pub(crate) const fn from_raw(raw: u64) -> Option<Self> {
        if raw == 0 || raw > TAB_ID_LIMIT {
            None
        } else {
            Some(Self(raw))
        }
    }

    #[must_use]
    pub(crate) fn deep_link(self) -> String {
        format!("{TAB_LINK_PREFIX}{:016x}", self.0)
    }

    #[must_use]
    pub(crate) fn from_deep_link(value: &str) -> Option<Self> {
        let raw = value.strip_prefix(TAB_LINK_PREFIX)?;
        if value.len() != TAB_DEEP_LINK_LEN
            || raw.len() != 16
            || !raw
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return None;
        }
        Self::from_raw(u64::from_str_radix(raw, 16).ok()?)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TabOrder {
    ids: Vec<TabId>,
    selected: Option<TabId>,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RemoveResult {
    pub(crate) removed: TabId,
    pub(crate) selected: Option<TabId>,
    pub(crate) selection_changed: bool,
}

impl TabOrder {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            ids: Vec::new(),
            selected: None,
            generation: 0,
        }
    }

    /// Starts a new controller around an already-live tab. Detaching moves the view and
    /// session rather than recreating them, so the imported stable ID must stay valid.
    #[must_use]
    pub(crate) fn from_single(id: TabId) -> Self {
        Self {
            ids: vec![id],
            selected: Some(id),
            generation: 1,
        }
    }

    #[must_use]
    pub(crate) fn ids(&self) -> &[TabId] {
        &self.ids
    }

    #[must_use]
    pub(crate) const fn selected(&self) -> Option<TabId> {
        self.selected
    }

    #[must_use]
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    /// Appends and selects one new tab. IDs are never reused anywhere in this process.
    pub(crate) fn push_selected(&mut self) -> TabId {
        let id = TabId(allocate_tab_id());
        self.ids.push(id);
        self.selected = Some(id);
        self.bump_generation();
        id
    }

    /// Inserts an already-live process-unique ID at a destination slot and selects it.
    /// Cross-window transfer allocates no replacement identity.
    pub(crate) fn insert_selected(&mut self, id: TabId, insertion: usize) -> bool {
        if self.ids.contains(&id) {
            return false;
        }
        self.ids.insert(insertion.min(self.ids.len()), id);
        self.selected = Some(id);
        self.bump_generation();
        true
    }

    /// Inserts an already-live ID without changing the selection (transfer rollback of a
    /// background tab). An empty order has nothing else to select, so the ID becomes it.
    pub(crate) fn insert(&mut self, id: TabId, insertion: usize) -> bool {
        if self.ids.contains(&id) {
            return false;
        }
        self.ids.insert(insertion.min(self.ids.len()), id);
        if self.selected.is_none() {
            self.selected = Some(id);
        }
        self.bump_generation();
        true
    }

    /// Pure preflight for a cross-window move: the source must own the ID, the
    /// destination must not, and both windows must differ. Unit tests cover the rule
    /// without constructing AppKit windows.
    #[must_use]
    pub(crate) fn can_transfer(
        source_ids: &[TabId],
        destination_ids: &[TabId],
        same_window: bool,
        id: TabId,
    ) -> bool {
        !same_window && source_ids.contains(&id) && !destination_ids.contains(&id)
    }

    /// Clamps a drop slot into the destination order. Insertion uses pre-removal slots,
    /// so an index past the end lands after the last tab.
    #[must_use]
    pub(crate) fn clamp_insertion(insertion: usize, destination_len: usize) -> usize {
        insertion.min(destination_len)
    }

    /// Selects a live ID. Stale async completions are harmless no-ops.
    pub(crate) fn select(&mut self, id: TabId) -> bool {
        if self.selected == Some(id) || !self.ids.contains(&id) {
            return false;
        }
        self.selected = Some(id);
        self.bump_generation();
        true
    }

    /// Removes a live ID and chooses the tab that occupied its slot, falling back to the
    /// previous last tab. Removing an inactive tab preserves the current selection.
    pub(crate) fn remove(&mut self, id: TabId) -> Option<RemoveResult> {
        let index = self.ids.iter().position(|candidate| *candidate == id)?;
        let was_selected = self.selected == Some(id);
        self.ids.remove(index);
        if was_selected {
            self.selected = self.ids.get(index).or_else(|| self.ids.last()).copied();
        }
        self.bump_generation();
        Some(RemoveResult {
            removed: id,
            selected: self.selected,
            selection_changed: was_selected,
        })
    }

    /// Moves `id` to an insertion slot in the pre-removal order (`0..=len`). A drag to
    /// either edge of its current slot is a no-op and does not invalidate the header.
    pub(crate) fn reorder(&mut self, id: TabId, insertion: usize) -> bool {
        let Some(source) = self.ids.iter().position(|candidate| *candidate == id) else {
            return false;
        };
        let insertion = insertion.min(self.ids.len());
        let target = if source < insertion {
            insertion.saturating_sub(1)
        } else {
            insertion
        };
        if source == target {
            return false;
        }
        let id = self.ids.remove(source);
        self.ids.insert(target, id);
        self.bump_generation();
        true
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn mark_changed(&mut self) {
        self.bump_generation();
    }
}

impl Default for TabOrder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        TAB_ID_LIMIT, TAB_ID_SEED_MASK, TabId, TabOrder, allocate_tab_id, next_tab_id, tab_id_seed,
    };

    const TAB_ID_EXHAUSTED: u64 = TAB_ID_LIMIT + 1;

    #[test]
    fn ids_are_stable_monotonic_and_never_indices() {
        let mut tabs = TabOrder::new();
        let first = tabs.push_selected();
        let second = tabs.push_selected();
        let third = tabs.push_selected();
        assert!(first.raw() < second.raw() && second.raw() < third.raw());
        assert_eq!(tabs.selected(), Some(third));
        tabs.remove(second).unwrap();
        let fourth = tabs.push_selected();
        assert!(fourth.raw() > third.raw());
        assert_eq!(tabs.ids(), &[first, third, fourth]);
    }

    #[test]
    fn closing_selected_chooses_same_slot_then_previous_last() {
        let mut tabs = TabOrder::new();
        let first = tabs.push_selected();
        let second = tabs.push_selected();
        let third = tabs.push_selected();
        tabs.select(second);
        let middle = tabs.remove(second).unwrap();
        assert!(middle.selection_changed);
        assert_eq!(middle.selected, Some(third));
        tabs.remove(third).unwrap();
        assert_eq!(tabs.selected(), Some(first));
        tabs.remove(first).unwrap();
        assert_eq!(tabs.selected(), None);
    }

    #[test]
    fn closing_inactive_preserves_selection() {
        let mut tabs = TabOrder::new();
        let first = tabs.push_selected();
        let second = tabs.push_selected();
        let generation = tabs.generation();
        let result = tabs.remove(first).unwrap();
        assert!(!result.selection_changed);
        assert_eq!(result.selected, Some(second));
        assert_eq!(tabs.generation(), generation + 1);
    }

    #[test]
    fn reorder_uses_pre_removal_insertion_slots() {
        let mut tabs = TabOrder::new();
        let a = tabs.push_selected();
        let b = tabs.push_selected();
        let c = tabs.push_selected();
        let d = tabs.push_selected();
        assert!(tabs.reorder(a, 4));
        assert_eq!(tabs.ids(), &[b, c, d, a]);
        assert!(tabs.reorder(d, 0));
        assert_eq!(tabs.ids(), &[d, b, c, a]);
        assert_eq!(tabs.selected(), Some(d));
    }

    #[test]
    fn no_op_and_stale_operations_do_not_change_generation() {
        let mut tabs = TabOrder::new();
        let first = tabs.push_selected();
        let stale = {
            let id = tabs.push_selected();
            tabs.remove(id).unwrap();
            id
        };
        tabs.select(first);
        let generation = tabs.generation();
        assert!(!tabs.select(first));
        assert!(!tabs.select(stale));
        assert!(!tabs.reorder(first, 1));
        assert!(!tabs.reorder(stale, 0));
        assert_eq!(tabs.generation(), generation);
    }

    #[test]
    fn twenty_tabs_reorder_without_changing_identity_or_selection() {
        let mut tabs = TabOrder::new();
        let ids: Vec<_> = (0..20).map(|_| tabs.push_selected()).collect();
        let selected = tabs.selected();
        assert!(tabs.reorder(ids[10], 0));
        assert!(tabs.reorder(ids[0], 20));
        assert_eq!(tabs.ids().len(), 20);
        assert!(ids.iter().all(|id| tabs.ids().contains(id)));
        assert_eq!(tabs.selected(), selected);
    }

    #[test]
    fn detached_identity_can_seed_a_new_controller_without_id_reuse() {
        let mut original = TabOrder::new();
        let imported = original.push_selected();
        let mut tabs = TabOrder::from_single(imported);
        assert_eq!(tabs.ids(), &[imported]);
        assert_eq!(tabs.selected(), Some(imported));
        assert_ne!(tabs.push_selected(), imported);
    }

    #[test]
    fn imported_identity_inserts_once_and_selection_follows_the_move() {
        let mut source = TabOrder::new();
        let first = source.push_selected();
        let moved = source.push_selected();
        let mut destination = TabOrder::new();
        let kept = destination.push_selected();
        assert!(destination.insert_selected(moved, 5));
        assert_eq!(destination.ids(), &[kept, moved]);
        assert_eq!(destination.selected(), Some(moved));
        assert!(!destination.insert_selected(moved, 0));
        assert!(!destination.insert_selected(kept, 0));
        assert_eq!(destination.ids(), &[kept, moved]);
        assert!(source.remove(moved).is_some());
        assert_eq!(source.ids(), &[first]);
    }

    #[test]
    fn a_rolled_back_background_tab_returns_to_its_slot_without_taking_selection() {
        let mut tabs = TabOrder::new();
        let first = tabs.push_selected();
        let moved = tabs.push_selected();
        let last = tabs.push_selected();
        tabs.select(first);
        tabs.remove(moved).unwrap();
        let generation = tabs.generation();
        assert!(tabs.insert(moved, 1));
        assert_eq!(tabs.ids(), &[first, moved, last]);
        assert_eq!(tabs.selected(), Some(first));
        assert_eq!(tabs.generation(), generation + 1);
        assert!(!tabs.insert(moved, 0), "a live ID is never inserted twice");

        let mut empty = TabOrder::new();
        assert!(empty.insert(moved, 7));
        assert_eq!(empty.selected(), Some(moved));
    }

    #[test]
    fn transfer_preflight_rejects_same_window_missing_and_duplicate_ids() {
        let mut source = TabOrder::new();
        let first = source.push_selected();
        let moved = source.push_selected();
        let mut destination = TabOrder::new();
        let kept = destination.push_selected();
        assert!(TabOrder::can_transfer(
            source.ids(),
            destination.ids(),
            false,
            moved
        ));
        assert!(!TabOrder::can_transfer(
            source.ids(),
            destination.ids(),
            true,
            moved
        ));
        assert!(!TabOrder::can_transfer(
            source.ids(),
            source.ids(),
            false,
            moved
        ));
        assert!(!TabOrder::can_transfer(
            &[first],
            destination.ids(),
            false,
            moved
        ));
        assert!(!TabOrder::can_transfer(
            source.ids(),
            &[moved, kept],
            false,
            moved
        ));
        assert_eq!(TabOrder::clamp_insertion(99, destination.ids().len()), 1);
        assert_eq!(TabOrder::clamp_insertion(1, destination.ids().len()), 1);
        assert_eq!(TabOrder::clamp_insertion(0, destination.ids().len()), 0);
    }

    #[test]
    fn deep_links_are_canonical_and_strict() {
        let id = TabId::from_raw(0x1234).unwrap();
        let link = id.deep_link();
        assert_eq!(link, "metalterm://tab/0000000000001234");
        assert_eq!(TabId::from_deep_link(&link), Some(id));
        for invalid in [
            "metalterm://tab/1234",
            "metalterm://tab/0000000000000000",
            "metalterm://tab/0000000000001234/extra",
            "metalterm://tab/0000000000001234?query=1",
            "metalterm://tab/0000000000001234#fragment",
            "metalterm://tab/000000000000ABCD",
            "metalterm://tab:443/0000000000001234",
            "metalterm://user@tab/0000000000001234",
            "metalterm://other/0000000000001234",
            "https://tab/0000000000001234",
            "metalterm://tab/4000000000000000",
            "metalterm://tab/ffffffffffffffff",
        ] {
            assert_eq!(TabId::from_deep_link(invalid), None, "{invalid}");
        }
        let largest = TabId::from_raw(TAB_ID_LIMIT).unwrap();
        assert_eq!(TabId::from_deep_link(&largest.deep_link()), Some(largest));
    }

    #[test]
    fn allocator_seed_and_exhaustion_boundaries_leave_the_promised_headroom() {
        assert_eq!(tab_id_seed(0), 1);
        assert_eq!(tab_id_seed(u64::MAX), TAB_ID_SEED_MASK);
        assert_eq!(next_tab_id(1), Some(2));
        assert_eq!(next_tab_id(TAB_ID_LIMIT - 1), Some(TAB_ID_LIMIT));
        assert_eq!(next_tab_id(TAB_ID_LIMIT), Some(TAB_ID_EXHAUSTED));
        assert_eq!(next_tab_id(TAB_ID_EXHAUSTED), None);
        assert!(TAB_ID_LIMIT - tab_id_seed(u64::MAX) >= 1_u64 << 61);
    }

    #[test]
    fn allocator_returns_the_last_valid_id_before_entering_its_sentinel() {
        let allocator = AtomicU64::new(TAB_ID_LIMIT - 1);
        assert_eq!(
            allocator.fetch_update(Ordering::Relaxed, Ordering::Relaxed, next_tab_id),
            Ok(TAB_ID_LIMIT - 1),
        );
        assert_eq!(
            allocator.fetch_update(Ordering::Relaxed, Ordering::Relaxed, next_tab_id),
            Ok(TAB_ID_LIMIT),
        );
        assert_eq!(allocator.load(Ordering::Relaxed), TAB_ID_EXHAUSTED);
        assert_eq!(
            allocator.fetch_update(Ordering::Relaxed, Ordering::Relaxed, next_tab_id),
            Err(TAB_ID_EXHAUSTED),
        );
    }

    #[test]
    fn process_wide_allocator_is_unique_under_concurrent_window_creation() {
        const WORKERS: usize = 8;
        const IDS_PER_WORKER: usize = 512;
        let mut workers = Vec::with_capacity(WORKERS);
        for _ in 0..WORKERS {
            workers.push(std::thread::spawn(|| {
                (0..IDS_PER_WORKER)
                    .map(|_| allocate_tab_id())
                    .collect::<Vec<_>>()
            }));
        }
        let mut ids = HashSet::with_capacity(WORKERS * IDS_PER_WORKER);
        for worker in workers {
            for id in worker.join().expect("allocator worker panicked") {
                assert!(ids.insert(id), "allocator repeated {id:016x}");
                assert!((1..=TAB_ID_LIMIT).contains(&id));
            }
        }
        assert_eq!(ids.len(), WORKERS * IDS_PER_WORKER);
    }

    #[test]
    fn fifty_tab_state_machine_matches_a_reference_model() {
        let mut tabs = TabOrder::new();
        let mut ids = Vec::<TabId>::new();
        let mut selected = None;
        let stale = TabId::from_raw(TAB_ID_LIMIT).unwrap();
        let mut random = 0x6a09_e667_f3bc_c909_u64;

        for step in 0..20_000 {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let before_generation = tabs.generation();
            let mut changed = false;
            match random % 4 {
                0 if ids.len() < 50 => {
                    let id = tabs.push_selected();
                    ids.push(id);
                    selected = Some(id);
                    changed = true;
                }
                1 => {
                    let candidate = if ids.is_empty() || random & 8 != 0 {
                        stale
                    } else {
                        ids[(random as usize >> 8) % ids.len()]
                    };
                    let expected = ids.contains(&candidate) && selected != Some(candidate);
                    assert_eq!(tabs.select(candidate), expected, "select step {step}");
                    if expected {
                        selected = Some(candidate);
                        changed = true;
                    }
                }
                2 => {
                    let candidate = if ids.is_empty() || random & 16 != 0 {
                        stale
                    } else {
                        ids[(random as usize >> 12) % ids.len()]
                    };
                    let index = ids.iter().position(|id| *id == candidate);
                    let was_selected = selected == Some(candidate);
                    let expected_selected = index.map(|index| {
                        ids.remove(index);
                        if was_selected {
                            selected = ids.get(index).or_else(|| ids.last()).copied();
                        }
                        selected
                    });
                    let result = tabs.remove(candidate);
                    assert_eq!(
                        result.as_ref().map(|result| result.selected),
                        expected_selected,
                        "remove step {step}"
                    );
                    if let Some(result) = result {
                        assert_eq!(result.removed, candidate);
                        assert_eq!(result.selection_changed, was_selected);
                        changed = true;
                    }
                }
                _ => {
                    let candidate = if ids.is_empty() || random & 32 != 0 {
                        stale
                    } else {
                        ids[(random as usize >> 16) % ids.len()]
                    };
                    let insertion = (random as usize >> 24) % (ids.len() + 3);
                    let expected = if let Some(source) = ids.iter().position(|id| *id == candidate)
                    {
                        let insertion = insertion.min(ids.len());
                        let target = if source < insertion {
                            insertion.saturating_sub(1)
                        } else {
                            insertion
                        };
                        if source == target {
                            false
                        } else {
                            let id = ids.remove(source);
                            ids.insert(target, id);
                            true
                        }
                    } else {
                        false
                    };
                    assert_eq!(
                        tabs.reorder(candidate, insertion),
                        expected,
                        "reorder step {step}"
                    );
                    changed = expected;
                }
            }

            assert_eq!(tabs.ids(), ids.as_slice(), "order step {step}");
            assert_eq!(tabs.selected(), selected, "selection step {step}");
            assert_eq!(
                tabs.generation(),
                before_generation + u64::from(changed),
                "generation step {step}"
            );
            assert_eq!(tabs.ids().is_empty(), tabs.selected().is_none());
            let unique = tabs.ids().iter().copied().collect::<HashSet<_>>();
            assert_eq!(unique.len(), tabs.ids().len(), "duplicate step {step}");
            assert!(
                tabs.selected().is_none_or(|id| tabs.ids().contains(&id)),
                "orphan selection step {step}"
            );
        }
    }
}
