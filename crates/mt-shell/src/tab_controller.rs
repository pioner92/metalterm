//! Main-thread ownership for custom tabs inside one terminal window.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{NSView, NSWindowOrderingMode};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};

use crate::tab_model::{TabId, TabOrder};
use crate::view::guard;

const FALLBACK_TAB_TITLE: &str = "Terminal";
pub(crate) const TAB_SUCCESS_LIFETIME: Duration = Duration::from_millis(1_200);

pub(crate) struct RootIvars {
    id: TabId,
    pane_root: RefCell<Option<Retained<NSView>>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTTabRootView"]
    #[ivars = RootIvars]
    pub(crate) struct TabRootView;

    impl TabRootView {
        #[unsafe(method(layout))]
        fn layout(&self) {
            guard("tab root layout", || {
                let _: () = unsafe { msg_send![super(self), layout] };
                if let Some(root) = self.pane_root() {
                    let bounds = self.bounds();
                    let frame = NSRect::new(NSPoint::ZERO, bounds.size);
                    if root.frame() != frame {
                        root.setFrame(frame);
                    }
                }
            });
        }
    }
);

impl TabRootView {
    fn new(mtm: MainThreadMarker, id: TabId, frame: NSRect, root: &NSView) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RootIvars {
            id,
            pane_root: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setAutoresizesSubviews(false);
        root.setFrame(NSRect::new(NSPoint::ZERO, frame.size));
        this.addSubview(root);
        *this.ivars().pane_root.borrow_mut() = Some(root.retain());
        this
    }

    /// Placeholder wrapper for a detach destination allocated before the source tab is
    /// extracted. It owns no pane or session; the real record replaces it atomically.
    fn new_detached_seed(mtm: MainThreadMarker, id: TabId, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RootIvars {
            id,
            pane_root: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setAutoresizesSubviews(false);
        this.setHidden(true);
        this
    }

    #[must_use]
    pub(crate) fn id(&self) -> TabId {
        self.ivars().id
    }

    #[must_use]
    pub(crate) fn pane_root(&self) -> Option<Retained<NSView>> {
        self.ivars().pane_root.borrow().clone()
    }

    /// Stages the next split root while the previous tree is still attached to the same
    /// window. The caller can then move the old root under it without a window=nil edge.
    pub(crate) fn stage_pane_root(&self, root: &NSView) {
        root.setFrame(NSRect::new(NSPoint::ZERO, self.bounds().size));
        self.addSubview_positioned_relativeTo(
            root,
            NSWindowOrderingMode::Above,
            self.pane_root().as_deref(),
        );
        *self.ivars().pane_root.borrow_mut() = Some(root.retain());
        self.setNeedsLayout(true);
        self.layoutSubtreeIfNeeded();
    }
}

pub(crate) struct TabRecord {
    pub(crate) id: TabId,
    pub(crate) root: Retained<TabRootView>,
    pub(crate) title: String,
    pub(crate) rename: Option<String>,
    /// Last terminal pane that owned keyboard focus in this tab. Keeping the responder
    /// identity avoids sending users back to the first split whenever they switch tabs.
    pub(crate) focus: Option<Retained<NSView>>,
    activity: TabActivityPresentation,
    primary_activity: Option<TabActivitySource>,
    extra_activities: Vec<TabActivitySource>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TabActivitySource {
    owner: usize,
    revision: u64,
    completion_epoch: u32,
    dismissed_completion_epoch: u32,
    success_seen_at: Option<Instant>,
    activity: mt_gpu::TabActivity,
    changed_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivitySourceUpdate {
    Unchanged,
    IgnoredIdle,
    Updated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TabActivityPresentation {
    pub(crate) activity: mt_gpu::TabActivity,
    pub(crate) changed_at: Instant,
    /// Earliest success hidden anywhere under this aggregate (for example by a running
    /// split). The header already walks visible presentations for animation, so carrying
    /// this scalar lets it retire a masked success at the right time without rescanning
    /// every pane source on every display-synchronised frame.
    pub(crate) success_deadline: Option<Instant>,
}

pub(crate) struct RestoredTabRecord {
    pub(crate) pane_root: Retained<NSView>,
    pub(crate) title: String,
    pub(crate) rename: Option<String>,
    pub(crate) focus: Option<Retained<NSView>>,
}

pub(crate) struct TabStateSnapshot {
    pub(crate) pane_root: Retained<NSView>,
    pub(crate) title: String,
    pub(crate) rename: Option<String>,
    pub(crate) selected: bool,
    pub(crate) focus: Option<Retained<NSView>>,
}

impl TabRecord {
    #[must_use]
    pub(crate) fn label(&self) -> &str {
        self.rename
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| (!self.title.trim().is_empty()).then_some(self.title.as_str()))
            .unwrap_or(FALLBACK_TAB_TITLE)
    }

    fn idle_activity() -> TabActivityPresentation {
        TabActivityPresentation {
            activity: mt_gpu::TabActivity::Idle,
            changed_at: Instant::now(),
            success_deadline: None,
        }
    }

    fn aggregate_activity(&self) -> mt_gpu::TabActivity {
        aggregate_activities(
            self.primary_activity
                .iter()
                .chain(self.extra_activities.iter())
                .map(|source| source.activity),
        )
    }

    fn refresh_activity_with_edge(&mut self, now: Instant, force_edge: bool) -> bool {
        let activity = self.aggregate_activity();
        let success_deadline = next_success_deadline(
            &self.primary_activity,
            &self.extra_activities,
            TAB_SUCCESS_LIFETIME,
        );
        update_activity_presentation(
            &mut self.activity,
            activity,
            success_deadline,
            now,
            force_edge,
        )
    }

    fn refresh_activity(&mut self, now: Instant) -> bool {
        self.refresh_activity_with_edge(now, false)
    }

    fn acknowledge_completion(&mut self, now: Instant) -> bool {
        clear_completion_sources(&mut self.primary_activity, &mut self.extra_activities);
        self.refresh_activity(now)
    }
}

pub(crate) struct TabController {
    order: TabOrder,
    records: Vec<TabRecord>,
}

pub(crate) struct SelectionTransition {
    pub(crate) previous: Option<Retained<TabRootView>>,
    pub(crate) selected: Retained<TabRootView>,
    pub(crate) focus: Option<Retained<NSView>>,
}

pub(crate) struct RemovalTransition {
    pub(crate) removed: Retained<TabRootView>,
}

pub(crate) struct DetachmentTransition {
    pub(crate) record: TabRecord,
    pub(crate) selected: Option<Retained<TabRootView>>,
    pub(crate) selection_changed: bool,
    pub(crate) focus: Option<Retained<NSView>>,
}

impl TabController {
    #[must_use]
    pub(crate) fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        pane_root: &NSView,
        title: String,
    ) -> Self {
        let mut order = TabOrder::new();
        let id = order.push_selected();
        let root = TabRootView::new(mtm, id, frame, pane_root);
        Self {
            order,
            records: vec![TabRecord {
                id,
                root,
                title,
                rename: None,
                focus: Some(pane_root.retain()),
                activity: TabRecord::idle_activity(),
                primary_activity: None,
                extra_activities: Vec::new(),
            }],
        }
    }

    /// Adopts one live tab extracted from another window. The wrapper and pane tree are
    /// reused verbatim, preserving PTYs, scrollback, splits, renderers, and stable ID.
    /// Seeding allocates no pane or process: the placeholder root is discarded as soon
    /// as the real record arrives via `replace_seeded_selected`.
    #[must_use]
    pub(crate) fn from_seeded_detached(mtm: MainThreadMarker, frame: NSRect, id: TabId) -> Self {
        let root = TabRootView::new_detached_seed(mtm, id, frame);
        Self {
            order: TabOrder::from_single(id),
            records: vec![TabRecord {
                id,
                root,
                title: String::new(),
                rename: None,
                focus: None,
                activity: TabRecord::idle_activity(),
                primary_activity: None,
                extra_activities: Vec::new(),
            }],
        }
    }

    /// Swaps the detach-window placeholder for the real moved record. Fails without
    /// consuming the record when the seed is missing, so the source rollback stays whole.
    pub(crate) fn replace_seeded_selected(
        &mut self,
        mut record: TabRecord,
    ) -> Result<SelectionTransition, TabRecord> {
        if self.order.ids() != [record.id] || self.records.len() != 1 {
            return Err(record);
        }
        let previous = self.records.pop().map(|seed| seed.root);
        let _ = record.acknowledge_completion(Instant::now());
        let selected = record.root.clone();
        let focus = record.focus.clone();
        self.records.push(record);
        // The label, focus and pane tree all changed under the same order; a header that
        // ever observed the seed generation must not treat this as a no-op.
        self.order.mark_changed();
        Ok(SelectionTransition {
            previous,
            selected,
            focus,
        })
    }

    pub(crate) fn from_restored(
        mtm: MainThreadMarker,
        frame: NSRect,
        tabs: Vec<RestoredTabRecord>,
        selected: usize,
    ) -> Option<Self> {
        if tabs.is_empty() || selected >= tabs.len() {
            return None;
        }
        let mut order = TabOrder::new();
        let mut records = Vec::with_capacity(tabs.len());
        for tab in tabs {
            let id = order.push_selected();
            records.push(TabRecord {
                id,
                root: TabRootView::new(mtm, id, frame, &tab.pane_root),
                title: tab.title,
                rename: tab.rename,
                focus: tab.focus,
                activity: TabRecord::idle_activity(),
                primary_activity: None,
                extra_activities: Vec::new(),
            });
        }
        let selected_id = *order.ids().get(selected)?;
        let _ = order.select(selected_id);
        Some(Self { order, records })
    }

    #[must_use]
    pub(crate) fn selected_id(&self) -> Option<TabId> {
        self.order.selected()
    }

    #[must_use]
    pub(crate) fn generation(&self) -> u64 {
        self.order.generation()
    }

    #[must_use]
    pub(crate) fn selected_index(&self) -> Option<usize> {
        let selected = self.selected_id()?;
        self.order.ids().iter().position(|id| *id == selected)
    }

    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.order.ids().len()
    }

    #[must_use]
    pub(crate) fn id_at(&self, index: usize) -> Option<TabId> {
        self.order.ids().get(index).copied()
    }

    #[must_use]
    pub(crate) fn ids(&self) -> &[TabId] {
        self.order.ids()
    }

    #[must_use]
    pub(crate) fn roots(&self) -> Vec<Retained<TabRootView>> {
        self.order
            .ids()
            .iter()
            .filter_map(|id| self.records.iter().find(|record| record.id == *id))
            .map(|record| record.root.clone())
            .collect()
    }

    pub(crate) fn set_all_root_frames(&self, frame: NSRect) {
        for record in &self.records {
            if record.root.frame() != frame {
                record.root.setFrame(frame);
                record.root.setNeedsLayout(true);
                record.root.layoutSubtreeIfNeeded();
            }
        }
    }

    /// Records in visible order. Every mutation keeps `records` aligned with `order`, so
    /// the slot at the same index is the hit; a misalignment falls back to a lookup by
    /// stable ID instead of silently dropping the tab — the zip this replaced would have
    /// omitted it from the restoration archive and the header in a release build.
    fn ordered_records(&self) -> impl Iterator<Item = &TabRecord> {
        self.order
            .ids()
            .iter()
            .enumerate()
            .filter_map(move |(index, id)| {
                let aligned = self.records.get(index).filter(|record| record.id == *id);
                debug_assert!(aligned.is_some(), "tab records must follow visible order");
                aligned.or_else(|| self.records.iter().find(|record| record.id == *id))
            })
    }

    #[must_use]
    pub(crate) fn state_snapshots(&self) -> Vec<TabStateSnapshot> {
        let selected = self.selected_id();
        self.ordered_records()
            .filter_map(|record| {
                Some(TabStateSnapshot {
                    pane_root: record.root.pane_root()?,
                    title: crate::window_restore::restorable_title_owned(&record.title)
                        .unwrap_or_default(),
                    rename: record
                        .rename
                        .as_deref()
                        .and_then(crate::window_restore::restorable_title_owned),
                    selected: selected == Some(record.id),
                    focus: record.focus.clone(),
                })
            })
            .collect()
    }

    #[must_use]
    pub(crate) fn selected_root(&self) -> Option<Retained<TabRootView>> {
        let selected = self.selected_id()?;
        self.records
            .iter()
            .find(|record| record.id == selected)
            .map(|record| record.root.clone())
    }

    #[must_use]
    pub(crate) fn selected_focus(&self) -> Option<Retained<NSView>> {
        self.selected_id().and_then(|id| self.focus(id))
    }

    #[must_use]
    pub(crate) fn focus(&self, id: TabId) -> Option<Retained<NSView>> {
        self.records
            .iter()
            .find(|record| record.id == id)
            .and_then(|record| record.focus.clone())
    }

    /// Checks the remembered pane without retaining it. The model pump calls this for every
    /// background pane, so avoiding a retain/release pair keeps the 20 Hz idle path cheap.
    #[must_use]
    pub(crate) fn focus_is(&self, id: TabId, view: &NSView) -> bool {
        self.records
            .iter()
            .find(|record| record.id == id)
            .and_then(|record| record.focus.as_deref())
            .is_some_and(|focus| std::ptr::eq(focus, view))
    }

    /// Remembers focus only when the responder belongs to the selected tab. Field editors
    /// and stale responders from another tab must never overwrite a valid pane identity.
    pub(crate) fn remember_selected_focus(&mut self, focus: Option<&NSView>) {
        let Some(selected) = self.selected_id() else {
            return;
        };
        let Some(focus) = focus.filter(|view| tab_id_for_view(view) == Some(selected)) else {
            return;
        };
        if let Some(record) = self.records.iter_mut().find(|record| record.id == selected) {
            record.focus = Some(focus.retain());
        }
    }

    pub(crate) fn remember_focus(&mut self, id: TabId, focus: &NSView) -> bool {
        if tab_id_for_view(focus) != Some(id) {
            return false;
        }
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        record.focus = Some(focus.retain());
        true
    }

    #[must_use]
    pub(crate) fn root(&self, id: TabId) -> Option<Retained<TabRootView>> {
        self.records
            .iter()
            .find(|record| record.id == id)
            .map(|record| record.root.clone())
    }

    #[must_use]
    pub(crate) fn pane_root(&self) -> Option<Retained<NSView>> {
        self.selected_root()?.pane_root()
    }

    pub(crate) fn stage_selected_pane_root(&self, root: &NSView) -> bool {
        let Some(wrapper) = self.selected_root() else {
            return false;
        };
        wrapper.stage_pane_root(root);
        true
    }

    pub(crate) fn stage_pane_root(&self, id: TabId, root: &NSView) -> bool {
        let Some(wrapper) = self
            .records
            .iter()
            .find(|record| record.id == id)
            .map(|r| &r.root)
        else {
            return false;
        };
        wrapper.stage_pane_root(root);
        true
    }

    pub(crate) fn push_selected(
        &mut self,
        mtm: MainThreadMarker,
        frame: NSRect,
        pane_root: &NSView,
        title: String,
    ) -> (TabId, SelectionTransition) {
        let previous = self.selected_root();
        let id = self.order.push_selected();
        let root = TabRootView::new(mtm, id, frame, pane_root);
        self.records.push(TabRecord {
            id,
            root: root.clone(),
            title,
            rename: None,
            focus: Some(pane_root.retain()),
            activity: TabRecord::idle_activity(),
            primary_activity: None,
            extra_activities: Vec::new(),
        });
        (
            id,
            SelectionTransition {
                previous,
                selected: root,
                focus: Some(pane_root.retain()),
            },
        )
    }

    /// Adopts one live record from another controller at the requested visual slot.
    /// The stable ID, wrapper, pane tree, focus identity and PTY are moved verbatim.
    /// Duplicate IDs are rejected without consuming the record so a failed transfer
    /// can roll the source side back with the live tree intact.
    pub(crate) fn insert_detached_selected(
        &mut self,
        insertion: usize,
        mut record: TabRecord,
    ) -> Result<SelectionTransition, TabRecord> {
        let previous = self.selected_root();
        let id = record.id;
        let selected = record.root.clone();
        let focus = record.focus.clone();
        let target = insertion.min(self.records.len());
        if !self.order.insert_selected(id, insertion) {
            return Err(record);
        }
        let _ = record.acknowledge_completion(Instant::now());
        self.records.insert(target, record);
        Ok(SelectionTransition {
            previous,
            selected,
            focus,
        })
    }

    /// Puts a live record back at `insertion` without selecting it. Transfer rollback uses
    /// this for a background tab, so a refused move never changes what the user was on.
    pub(crate) fn insert_detached(
        &mut self,
        insertion: usize,
        record: TabRecord,
    ) -> Result<(), TabRecord> {
        let target = insertion.min(self.records.len());
        if !self.order.insert(record.id, insertion) {
            return Err(record);
        }
        self.records.insert(target, record);
        Ok(())
    }

    pub(crate) fn select_index(&mut self, index: usize) -> Option<SelectionTransition> {
        let id = *self.order.ids().get(index)?;
        self.select_id(id)
    }

    pub(crate) fn select_id(&mut self, id: TabId) -> Option<SelectionTransition> {
        let previous = self.selected_root();
        if !self.order.select(id) {
            return None;
        }
        if let Some(record) = self.records.iter_mut().find(|record| record.id == id) {
            let _ = record.acknowledge_completion(Instant::now());
        }
        Some(SelectionTransition {
            previous,
            selected: self.selected_root()?,
            focus: self.focus(id),
        })
    }

    pub(crate) fn select_relative(&mut self, delta: isize) -> Option<SelectionTransition> {
        let current = self.selected_index()?;
        let len = self.order.ids().len();
        if len < 2 {
            return None;
        }
        let target = if delta < 0 {
            current.checked_sub(1).unwrap_or(len - 1)
        } else {
            (current + 1) % len
        };
        self.select_index(target)
    }

    pub(crate) fn acknowledge_selected_activity(&mut self) -> bool {
        let Some(selected) = self.selected_id() else {
            return false;
        };
        let Some(record) = self.records.iter_mut().find(|record| record.id == selected) else {
            return false;
        };
        if !record.acknowledge_completion(Instant::now()) {
            return false;
        }
        self.order.mark_changed();
        true
    }

    #[must_use]
    pub(crate) fn is_selected(&self, id: TabId) -> bool {
        self.selected_id() == Some(id)
    }

    /// Returns `(stored_changed, visible_label_changed)`. A renamed tab still stores the
    /// newest shell title for rename removal/restoration, but does not invalidate header
    /// geometry on every hidden OSC title update.
    pub(crate) fn set_title(&mut self, id: TabId, title: &str) -> (bool, bool) {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return (false, false);
        };
        if record.title == title {
            return (false, false);
        }
        title.clone_into(&mut record.title);
        if record.rename.is_none() {
            self.order.mark_changed();
            (true, true)
        } else {
            (true, false)
        }
    }

    #[must_use]
    pub(crate) fn label(&self, id: TabId) -> Option<String> {
        let record = self.records.iter().find(|record| record.id == id)?;
        Some(record.label().to_owned())
    }

    #[must_use]
    pub(crate) fn selected_label(&self) -> Option<String> {
        self.label(self.selected_id()?)
    }

    pub(crate) fn rename(&mut self, id: TabId, name: Option<&str>) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        let name = name.map(str::to_owned);
        if record.rename == name {
            return false;
        }
        record.rename = name;
        self.order.mark_changed();
        true
    }

    pub(crate) fn remove(&mut self, id: TabId) -> Option<RemovalTransition> {
        let detached = self.detach(id)?;
        if detached.selection_changed {
            let _ = self.acknowledge_selected_activity();
        }
        Some(RemovalTransition {
            removed: detached.record.root,
        })
    }

    /// Removes a tab from this controller without tearing down its live pane tree.
    pub(crate) fn detach(&mut self, id: TabId) -> Option<DetachmentTransition> {
        let detached = self.records.iter().position(|record| record.id == id)?;
        let result = self.order.remove(id)?;
        let record = self.records.remove(detached);
        let focus = self.selected_id().and_then(|selected| self.focus(selected));
        Some(DetachmentTransition {
            record,
            selected: self.selected_root(),
            selection_changed: result.selection_changed,
            focus,
        })
    }

    pub(crate) fn reorder_index(&mut self, source: usize, insertion: usize) -> bool {
        let Some(id) = self.order.ids().get(source).copied() else {
            return false;
        };
        if !self.order.reorder(id, insertion) {
            return false;
        }
        let target = self
            .order
            .ids()
            .iter()
            .position(|candidate| *candidate == id)
            .expect("reordered tab remains live");
        let record = self.records.remove(source);
        debug_assert_eq!(record.id, id);
        self.records.insert(target, record);
        true
    }

    /// Copies labels into retained storage without reallocating established strings on
    /// title-only updates. Tab titles can change at OSC frequency, so this path must not
    /// rebuild a fresh `Vec<String>` for every generation.
    pub(crate) fn sync_labels(
        &self,
        labels: &mut Vec<String>,
        changed_indices: &mut Vec<usize>,
    ) -> bool {
        changed_indices.clear();
        let structure_changed = labels.len() != self.order.ids().len();
        labels.truncate(self.order.ids().len());
        changed_indices.reserve(self.order.ids().len());
        for (index, record) in self.ordered_records().enumerate() {
            let label = record.label();
            if let Some(existing) = labels.get_mut(index) {
                if existing != label {
                    label.clone_into(existing);
                    changed_indices.push(index);
                }
            } else {
                labels.push(label.to_owned());
                changed_indices.push(index);
            }
        }
        structure_changed || !changed_indices.is_empty()
    }

    /// Applies one pane's protocol state. The common one-pane tab stays allocation-free;
    /// split panes use retained overflow storage only when a second source first appears.
    pub(crate) fn set_activity(
        &mut self,
        id: TabId,
        owner: usize,
        snapshot: mt_gpu::TabActivitySnapshot,
        acknowledged: bool,
    ) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        let acknowledged_failure = acknowledged && snapshot.activity == mt_gpu::TabActivity::Failed;
        let now = Instant::now();
        let mut presentation_changed = false;
        if clear_expired_succeeded_sources(
            &mut record.primary_activity,
            &mut record.extra_activities,
            now,
            TAB_SUCCESS_LIFETIME,
        ) {
            presentation_changed |= record.refresh_activity(now);
        }
        presentation_changed |= acknowledged_failure && record.acknowledge_completion(now);
        let previous =
            activity_source(&record.primary_activity, &record.extra_activities, owner).copied();
        let source =
            activity_source_from_snapshot(owner, snapshot, previous, acknowledged_failure, now);
        let activity = source.activity;
        let source_update = update_activity_source(
            &mut record.primary_activity,
            &mut record.extra_activities,
            source,
        );
        match source_update {
            ActivitySourceUpdate::Unchanged | ActivitySourceUpdate::IgnoredIdle => {
                if presentation_changed {
                    self.order.mark_changed();
                }
                return presentation_changed;
            }
            ActivitySourceUpdate::Updated => {}
        }
        let aggregate = record.aggregate_activity();
        let repeated_completion = source_update == ActivitySourceUpdate::Updated
            && matches!(
                activity,
                mt_gpu::TabActivity::Succeeded | mt_gpu::TabActivity::Failed
            )
            && aggregate == activity;
        debug_assert_eq!(aggregate, record.aggregate_activity());
        presentation_changed |= record.refresh_activity_with_edge(now, repeated_completion);
        if !presentation_changed {
            return false;
        }
        self.order.mark_changed();
        true
    }

    /// Retires the visual success state after its bounded presentation lifetime. Source
    /// revisions stay intact, so a completed command cannot be republished by a later
    /// unchanged 20 Hz pane pump.
    pub(crate) fn expire_succeeded_activity(&mut self, now: Instant, lifetime: Duration) -> bool {
        let mut changed = false;
        for record in &mut self.records {
            if clear_expired_succeeded_sources(
                &mut record.primary_activity,
                &mut record.extra_activities,
                now,
                lifetime,
            ) {
                changed |= record.refresh_activity(now);
            }
        }
        if changed {
            self.order.mark_changed();
        }
        changed
    }

    pub(crate) fn forget_activity_source(&mut self, id: TabId, owner: usize) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        let now = Instant::now();
        let mut presentation_changed = false;
        if clear_expired_succeeded_sources(
            &mut record.primary_activity,
            &mut record.extra_activities,
            now,
            TAB_SUCCESS_LIFETIME,
        ) {
            presentation_changed |= record.refresh_activity(now);
        }
        let removed = remove_activity_source(
            &mut record.primary_activity,
            &mut record.extra_activities,
            owner,
        );
        if removed {
            presentation_changed |= record.refresh_activity(now);
        }
        if !presentation_changed {
            return false;
        }
        self.order.mark_changed();
        true
    }

    pub(crate) fn sync_activities(
        &self,
        activities: &mut Vec<TabActivityPresentation>,
        changed_indices: &mut Vec<usize>,
    ) -> bool {
        sync_activity_cache(
            self.ordered_records().map(|record| record.activity),
            self.order.ids().len(),
            activities,
            changed_indices,
        )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn backdate_activity_source_for_probe(
        &mut self,
        id: TabId,
        owner: usize,
        age: Duration,
    ) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        let Some(source) = record
            .primary_activity
            .iter_mut()
            .chain(record.extra_activities.iter_mut())
            .find(|source| source.owner == owner)
        else {
            return false;
        };
        let now = Instant::now();
        let backdated = now.checked_sub(age).unwrap_or(now);
        source.changed_at = backdated;
        if source.success_seen_at.is_some() {
            source.success_seen_at = Some(backdated);
        }
        if record.refresh_activity(now) {
            self.order.mark_changed();
        }
        true
    }
}

fn activity_rank(activity: mt_gpu::TabActivity) -> u8 {
    match activity {
        mt_gpu::TabActivity::Idle => 0,
        mt_gpu::TabActivity::Succeeded => 1,
        mt_gpu::TabActivity::Failed => 2,
        mt_gpu::TabActivity::Running => 3,
        mt_gpu::TabActivity::Progress(report) => match report.state {
            mt_core::ProgressState::Indeterminate => 4,
            mt_core::ProgressState::Set => 5,
            mt_core::ProgressState::Pause => 6,
            mt_core::ProgressState::Error => 7,
        },
    }
}

fn update_activity_presentation(
    presentation: &mut TabActivityPresentation,
    activity: mt_gpu::TabActivity,
    success_deadline: Option<Instant>,
    now: Instant,
    force_edge: bool,
) -> bool {
    let visible_edge = presentation.activity != activity || force_edge;
    if !visible_edge && presentation.success_deadline == success_deadline {
        return false;
    }
    presentation.activity = activity;
    presentation.success_deadline = success_deadline;
    if visible_edge {
        presentation.changed_at = now;
    }
    true
}

fn update_activity_source(
    primary: &mut Option<TabActivitySource>,
    extra: &mut Vec<TabActivitySource>,
    source: TabActivitySource,
) -> ActivitySourceUpdate {
    if let Some(existing) = primary
        .as_mut()
        .filter(|existing| existing.owner == source.owner)
    {
        if existing.revision == source.revision {
            return ActivitySourceUpdate::Unchanged;
        }
        *existing = source;
    } else if let Some(existing) = extra
        .iter_mut()
        .find(|existing| existing.owner == source.owner)
    {
        if existing.revision == source.revision {
            return ActivitySourceUpdate::Unchanged;
        }
        *existing = source;
    } else if source.activity == mt_gpu::TabActivity::Idle && source.dismissed_completion_epoch == 0
    {
        return ActivitySourceUpdate::IgnoredIdle;
    } else if primary.is_none() {
        *primary = Some(source);
    } else {
        extra.push(source);
    }
    ActivitySourceUpdate::Updated
}

fn activity_source_from_snapshot(
    owner: usize,
    snapshot: mt_gpu::TabActivitySnapshot,
    previous: Option<TabActivitySource>,
    acknowledged_failure: bool,
    changed_at: Instant,
) -> TabActivitySource {
    let previously_dismissed = previous.map_or(0, |source| source.dismissed_completion_epoch);
    let dismissed_completion_epoch = if acknowledged_failure {
        snapshot.completion_epoch
    } else {
        previously_dismissed
    };
    let stale_completion = snapshot.completion_epoch != 0
        && snapshot.completion_epoch == dismissed_completion_epoch
        && matches!(
            snapshot.activity,
            mt_gpu::TabActivity::Succeeded | mt_gpu::TabActivity::Failed
        );
    let activity = if acknowledged_failure || stale_completion {
        mt_gpu::TabActivity::Idle
    } else {
        snapshot.activity
    };
    let same_completion = previous.is_some_and(|source| {
        snapshot.completion_epoch != 0 && source.completion_epoch == snapshot.completion_epoch
    });
    let success_seen_at = match activity {
        mt_gpu::TabActivity::Succeeded => previous
            .filter(|_| same_completion)
            .and_then(|source| source.success_seen_at)
            .or(Some(changed_at)),
        mt_gpu::TabActivity::Progress(_) if same_completion => {
            previous.and_then(|source| source.success_seen_at)
        }
        _ => None,
    };
    TabActivitySource {
        owner,
        revision: snapshot.revision,
        completion_epoch: snapshot.completion_epoch,
        dismissed_completion_epoch,
        success_seen_at,
        activity,
        changed_at,
    }
}

fn clear_completion_sources(
    primary: &mut Option<TabActivitySource>,
    extra: &mut [TabActivitySource],
) {
    let clear = |source: &mut TabActivitySource| {
        if matches!(
            source.activity,
            mt_gpu::TabActivity::Succeeded | mt_gpu::TabActivity::Failed
        ) {
            source.activity = mt_gpu::TabActivity::Idle;
            source.dismissed_completion_epoch = source.completion_epoch;
            source.success_seen_at = None;
        }
    };
    if let Some(source) = primary.as_mut() {
        clear(source);
    }
    for source in extra {
        clear(source);
    }
}

fn clear_expired_succeeded_sources(
    primary: &mut Option<TabActivitySource>,
    extra: &mut [TabActivitySource],
    now: Instant,
    lifetime: Duration,
) -> bool {
    let mut cleared = false;
    let mut clear = |source: &mut TabActivitySource| {
        if source
            .success_seen_at
            .is_some_and(|seen| now.saturating_duration_since(seen) >= lifetime)
        {
            if source.activity == mt_gpu::TabActivity::Succeeded {
                source.activity = mt_gpu::TabActivity::Idle;
            }
            source.dismissed_completion_epoch = source.completion_epoch;
            source.success_seen_at = None;
            cleared = true;
        }
    };
    if let Some(source) = primary.as_mut() {
        clear(source);
    }
    for source in extra {
        clear(source);
    }
    cleared
}

fn next_success_deadline(
    primary: &Option<TabActivitySource>,
    extra: &[TabActivitySource],
    lifetime: Duration,
) -> Option<Instant> {
    primary
        .iter()
        .chain(extra.iter())
        .filter_map(|source| source.success_seen_at?.checked_add(lifetime))
        .min()
}

fn activity_source<'a>(
    primary: &'a Option<TabActivitySource>,
    extra: &'a [TabActivitySource],
    owner: usize,
) -> Option<&'a TabActivitySource> {
    primary
        .iter()
        .chain(extra.iter())
        .find(|source| source.owner == owner)
}

fn remove_activity_source(
    primary: &mut Option<TabActivitySource>,
    extra: &mut Vec<TabActivitySource>,
    owner: usize,
) -> bool {
    if primary.is_some_and(|source| source.owner == owner) {
        *primary = extra.pop();
        true
    } else if let Some(index) = extra.iter().position(|source| source.owner == owner) {
        extra.swap_remove(index);
        true
    } else {
        false
    }
}

fn aggregate_activities(
    activities: impl IntoIterator<Item = mt_gpu::TabActivity>,
) -> mt_gpu::TabActivity {
    activities
        .into_iter()
        .max_by_key(|activity| activity_rank(*activity))
        .unwrap_or(mt_gpu::TabActivity::Idle)
}

fn sync_activity_cache(
    wanted: impl IntoIterator<Item = TabActivityPresentation>,
    wanted_len: usize,
    activities: &mut Vec<TabActivityPresentation>,
    changed_indices: &mut Vec<usize>,
) -> bool {
    changed_indices.clear();
    let mut changed = activities.len() != wanted_len;
    activities.truncate(wanted_len);
    activities.reserve(wanted_len.saturating_sub(activities.len()));
    changed_indices.reserve(wanted_len);
    for (index, wanted) in wanted.into_iter().enumerate() {
        if let Some(existing) = activities.get_mut(index) {
            if *existing != wanted {
                *existing = wanted;
                changed = true;
                changed_indices.push(index);
            }
        } else {
            activities.push(wanted);
            changed = true;
            changed_indices.push(index);
        }
    }
    changed
}

/// Finds tab identity by walking only the view's ancestor chain. This is bounded by split
/// depth and performs no allocation, unlike scanning every tab tree in the window.
#[must_use]
pub(crate) fn tab_root_for_view(view: &NSView) -> Option<Retained<TabRootView>> {
    let mut cursor = Some(view.retain());
    while let Some(candidate) = cursor {
        match candidate.downcast::<TabRootView>() {
            Ok(root) => return Some(root),
            Err(candidate) => cursor = unsafe { candidate.superview() },
        }
    }
    None
}

#[must_use]
pub(crate) fn tab_id_for_view(view: &NSView) -> Option<TabId> {
    tab_root_for_view(view).map(|root| root.id())
}

#[cfg(test)]
mod activity_tests {
    use super::*;

    fn presentation(activity: mt_gpu::TabActivity, changed_at: Instant) -> TabActivityPresentation {
        TabActivityPresentation {
            activity,
            changed_at,
            success_deadline: None,
        }
    }

    fn source(
        owner: usize,
        revision: u64,
        activity: mt_gpu::TabActivity,
        changed_at: Instant,
    ) -> TabActivitySource {
        TabActivitySource {
            owner,
            revision,
            completion_epoch: if matches!(
                activity,
                mt_gpu::TabActivity::Succeeded | mt_gpu::TabActivity::Failed
            ) {
                u32::try_from(revision).unwrap_or(u32::MAX)
            } else {
                0
            },
            dismissed_completion_epoch: 0,
            success_seen_at: (activity == mt_gpu::TabActivity::Succeeded).then_some(changed_at),
            activity,
            changed_at,
        }
    }

    fn snapshot(
        revision: u64,
        completion_epoch: u32,
        activity: mt_gpu::TabActivity,
    ) -> mt_gpu::TabActivitySnapshot {
        mt_gpu::TabActivitySnapshot {
            revision,
            completion_epoch,
            activity,
        }
    }

    #[test]
    fn split_activity_priority_keeps_progress_and_badges_mutually_exclusive() {
        let progress = mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Set,
            progress: Some(25),
        });
        assert_eq!(
            aggregate_activities([
                mt_gpu::TabActivity::Idle,
                mt_gpu::TabActivity::Succeeded,
                mt_gpu::TabActivity::Failed,
                mt_gpu::TabActivity::Running,
                progress,
            ]),
            progress
        );
        assert_eq!(
            aggregate_activities([mt_gpu::TabActivity::Failed, mt_gpu::TabActivity::Succeeded,]),
            mt_gpu::TabActivity::Failed
        );
        assert_eq!(
            aggregate_activities([mt_gpu::TabActivity::Failed, mt_gpu::TabActivity::Running,]),
            mt_gpu::TabActivity::Running
        );
        assert_eq!(
            aggregate_activities(std::iter::empty()),
            mt_gpu::TabActivity::Idle
        );

        let progress = |state, progress| {
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport { state, progress })
        };
        assert_eq!(
            aggregate_activities([
                progress(mt_core::ProgressState::Error, Some(20)),
                progress(mt_core::ProgressState::Set, Some(90)),
                progress(mt_core::ProgressState::Pause, Some(60)),
                progress(mt_core::ProgressState::Indeterminate, Some(10)),
            ]),
            progress(mt_core::ProgressState::Error, Some(20)),
            "a split error must not be hidden by a later ordinary progress source"
        );
    }

    #[test]
    fn activity_cache_tracks_exact_slots_and_only_changed_indices() {
        let now = Instant::now();
        let idle = presentation(mt_gpu::TabActivity::Idle, now);
        let running = presentation(mt_gpu::TabActivity::Running, now);
        let failed = presentation(mt_gpu::TabActivity::Failed, now);
        let mut cache = Vec::new();
        let mut changed_indices = Vec::new();

        assert!(sync_activity_cache(
            [idle, running],
            2,
            &mut cache,
            &mut changed_indices
        ));
        assert_eq!(cache, [idle, running]);
        assert_eq!(changed_indices, [0, 1]);

        assert!(!sync_activity_cache(
            [idle, running],
            2,
            &mut cache,
            &mut changed_indices
        ));
        assert!(changed_indices.is_empty());

        assert!(sync_activity_cache(
            [idle, failed],
            2,
            &mut cache,
            &mut changed_indices
        ));
        assert_eq!(cache, [idle, failed]);
        assert_eq!(changed_indices, [1]);

        assert!(sync_activity_cache(
            [idle],
            1,
            &mut cache,
            &mut changed_indices
        ));
        assert_eq!(cache, [idle]);
        assert!(changed_indices.is_empty());

        assert!(sync_activity_cache(
            [idle, running],
            2,
            &mut cache,
            &mut changed_indices
        ));
        assert_eq!(cache, [idle, running]);
        assert_eq!(changed_indices, [1]);
    }

    #[test]
    fn repeated_completion_edge_restarts_presentation_without_restarting_steady_states() {
        let start = Instant::now();
        let next = start + Duration::from_millis(50);
        let mut success = presentation(mt_gpu::TabActivity::Succeeded, start);
        assert!(!update_activity_presentation(
            &mut success,
            mt_gpu::TabActivity::Succeeded,
            None,
            next,
            false
        ));
        assert_eq!(success.changed_at, start);
        assert!(update_activity_presentation(
            &mut success,
            mt_gpu::TabActivity::Succeeded,
            None,
            next,
            true
        ));
        assert_eq!(success.changed_at, next);

        let mut running = presentation(mt_gpu::TabActivity::Running, start);
        assert!(!update_activity_presentation(
            &mut running,
            mt_gpu::TabActivity::Running,
            None,
            next,
            false
        ));
        assert_eq!(running.changed_at, start);

        let masked_deadline = start + TAB_SUCCESS_LIFETIME;
        assert!(update_activity_presentation(
            &mut running,
            mt_gpu::TabActivity::Running,
            Some(masked_deadline),
            next,
            false
        ));
        assert_eq!(
            running.changed_at, start,
            "metadata must not restart the pulse"
        );
        assert_eq!(running.success_deadline, Some(masked_deadline));
    }

    #[test]
    fn source_lifecycle_is_revision_gated_and_keeps_the_one_pane_idle_path_empty() {
        let now = Instant::now();
        let mut primary = None;
        let mut extra = Vec::new();
        assert_eq!(extra.capacity(), 0);
        assert_eq!(
            update_activity_source(
                &mut primary,
                &mut extra,
                source(10, 1, mt_gpu::TabActivity::Idle, now)
            ),
            ActivitySourceUpdate::IgnoredIdle
        );
        assert!(primary.is_none());
        assert!(extra.is_empty());
        assert_eq!(extra.capacity(), 0, "idle must remain allocation-free");

        assert_eq!(
            update_activity_source(
                &mut primary,
                &mut extra,
                source(10, 2, mt_gpu::TabActivity::Running, now)
            ),
            ActivitySourceUpdate::Updated
        );
        assert_eq!(
            primary,
            Some(source(10, 2, mt_gpu::TabActivity::Running, now))
        );
        assert!(extra.is_empty());

        assert_eq!(
            update_activity_source(
                &mut primary,
                &mut extra,
                source(10, 2, mt_gpu::TabActivity::Failed, now)
            ),
            ActivitySourceUpdate::Unchanged
        );
        assert_eq!(
            primary,
            Some(source(10, 2, mt_gpu::TabActivity::Running, now)),
            "the source revision is authoritative"
        );

        assert_eq!(
            update_activity_source(
                &mut primary,
                &mut extra,
                source(10, 3, mt_gpu::TabActivity::Failed, now)
            ),
            ActivitySourceUpdate::Updated
        );
        let progress = mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Indeterminate,
            progress: Some(0),
        });
        assert_eq!(
            update_activity_source(&mut primary, &mut extra, source(20, 1, progress, now)),
            ActivitySourceUpdate::Updated
        );
        assert_eq!(extra, [source(20, 1, progress, now)]);

        clear_completion_sources(&mut primary, &mut extra);
        let cleared = primary.expect("primary source remains retained");
        assert_eq!(cleared.activity, mt_gpu::TabActivity::Idle);
        assert_eq!(cleared.dismissed_completion_epoch, 3);
        assert_eq!(extra, [source(20, 1, progress, now)]);

        assert!(remove_activity_source(&mut primary, &mut extra, 10));
        assert_eq!(primary, Some(source(20, 1, progress, now)));
        assert!(extra.is_empty());
        assert!(!remove_activity_source(&mut primary, &mut extra, 999));
    }

    #[test]
    fn masked_success_expires_from_its_source_time_without_touching_other_work() {
        let started = Instant::now();
        let expired = started + TAB_SUCCESS_LIFETIME;
        let mut primary = Some(source(1, 1, mt_gpu::TabActivity::Succeeded, started));
        let mut extra = vec![
            source(2, 1, mt_gpu::TabActivity::Failed, started),
            source(3, 1, mt_gpu::TabActivity::Running, started),
        ];
        assert_eq!(
            aggregate_activities(
                primary
                    .iter()
                    .chain(extra.iter())
                    .map(|source| source.activity)
            ),
            mt_gpu::TabActivity::Running
        );
        assert_eq!(
            next_success_deadline(&primary, &extra, TAB_SUCCESS_LIFETIME),
            Some(expired),
            "the visible aggregate must carry the masked source deadline"
        );
        assert!(!clear_expired_succeeded_sources(
            &mut primary,
            &mut extra,
            expired - Duration::from_millis(1),
            TAB_SUCCESS_LIFETIME
        ));
        assert!(clear_expired_succeeded_sources(
            &mut primary,
            &mut extra,
            expired,
            TAB_SUCCESS_LIFETIME
        ));
        let cleared = primary.expect("expired source remains retained");
        assert_eq!(cleared.activity, mt_gpu::TabActivity::Idle);
        assert_eq!(cleared.dismissed_completion_epoch, 1);
        assert_eq!(extra[0].activity, mt_gpu::TabActivity::Failed);
        assert_eq!(extra[1].activity, mt_gpu::TabActivity::Running);

        clear_completion_sources(&mut primary, &mut extra);
        assert_eq!(extra[0].activity, mt_gpu::TabActivity::Idle);
        assert_eq!(extra[1].activity, mt_gpu::TabActivity::Running);
        extra[1].activity = mt_gpu::TabActivity::Idle;
        assert_eq!(
            aggregate_activities(
                primary
                    .iter()
                    .chain(extra.iter())
                    .map(|source| source.activity)
            ),
            mt_gpu::TabActivity::Idle,
            "the old success must not reappear when the masking pane finishes"
        );
    }

    #[test]
    fn dismissed_completion_identity_survives_progress_remove_timeout_and_new_results() {
        let now = Instant::now();
        let progress = mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
            state: mt_core::ProgressState::Set,
            progress: Some(40),
        });

        let acknowledged_on_arrival = activity_source_from_snapshot(
            6,
            snapshot(1, 1, mt_gpu::TabActivity::Failed),
            None,
            true,
            now,
        );
        let mut empty_primary = None;
        let mut empty_extra = Vec::new();
        assert_eq!(
            update_activity_source(
                &mut empty_primary,
                &mut empty_extra,
                acknowledged_on_arrival
            ),
            ActivitySourceUpdate::Updated,
            "an acknowledged idle source must retain its completion identity"
        );
        assert_eq!(
            empty_primary
                .expect("dismissal source retained")
                .dismissed_completion_epoch,
            1
        );

        let mut failed = Some(activity_source_from_snapshot(
            7,
            snapshot(1, 1, mt_gpu::TabActivity::Failed),
            None,
            false,
            now,
        ));
        clear_completion_sources(&mut failed, &mut []);
        // Exercise the retained value explicitly: both a protocol remove and the
        // renderer's progress timeout publish this same underlying completion snapshot.
        let failed = failed.expect("dismissed source stays retained");
        let during_progress =
            activity_source_from_snapshot(7, snapshot(2, 1, progress), Some(failed), false, now);
        assert_eq!(during_progress.activity, progress);
        let after_remove = activity_source_from_snapshot(
            7,
            snapshot(3, 1, mt_gpu::TabActivity::Failed),
            Some(during_progress),
            false,
            now,
        );
        assert_eq!(after_remove.activity, mt_gpu::TabActivity::Idle);

        let new_failure = activity_source_from_snapshot(
            7,
            snapshot(4, 2, mt_gpu::TabActivity::Failed),
            Some(after_remove),
            false,
            now,
        );
        assert_eq!(new_failure.activity, mt_gpu::TabActivity::Failed);

        let hidden_progress =
            activity_source_from_snapshot(8, snapshot(0, 1, progress), None, false, now);
        let first_hidden_completion = activity_source_from_snapshot(
            8,
            snapshot(1, 1, mt_gpu::TabActivity::Failed),
            Some(hidden_progress),
            false,
            now,
        );
        assert_eq!(
            first_hidden_completion.activity,
            mt_gpu::TabActivity::Failed
        );

        let shown_before_progress = activity_source_from_snapshot(
            9,
            snapshot(1, 1, mt_gpu::TabActivity::Succeeded),
            None,
            false,
            now,
        );
        let mut masked_success = Some(activity_source_from_snapshot(
            9,
            snapshot(2, 1, progress),
            Some(shown_before_progress),
            false,
            now + Duration::from_millis(100),
        ));
        assert!(clear_expired_succeeded_sources(
            &mut masked_success,
            &mut [],
            now + TAB_SUCCESS_LIFETIME,
            TAB_SUCCESS_LIFETIME,
        ));
        let masked_success = masked_success.expect("progress remains visible");
        assert_eq!(masked_success.activity, progress);
        assert_eq!(masked_success.dismissed_completion_epoch, 1);
        assert_eq!(masked_success.success_seen_at, None);
        let after_success_progress = activity_source_from_snapshot(
            9,
            snapshot(3, 1, mt_gpu::TabActivity::Succeeded),
            Some(masked_success),
            false,
            now + TAB_SUCCESS_LIFETIME,
        );
        assert_eq!(after_success_progress.activity, mt_gpu::TabActivity::Idle);

        let mut shown_success = Some(shown_before_progress);
        clear_completion_sources(&mut shown_success, &mut []);
        let expired_success = activity_source_from_snapshot(
            9,
            snapshot(4, 1, mt_gpu::TabActivity::Succeeded),
            shown_success,
            false,
            now,
        );
        assert_eq!(expired_success.activity, mt_gpu::TabActivity::Idle);
        let new_success = activity_source_from_snapshot(
            9,
            snapshot(5, 2, mt_gpu::TabActivity::Succeeded),
            Some(expired_success),
            false,
            now,
        );
        assert_eq!(new_success.activity, mt_gpu::TabActivity::Succeeded);
    }
}
