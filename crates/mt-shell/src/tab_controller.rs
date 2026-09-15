//! Main-thread ownership for custom tabs inside one terminal window.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{NSView, NSWindowOrderingMode};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};

use crate::tab_model::{TabId, TabOrder};
use crate::view::guard;

const FALLBACK_TAB_TITLE: &str = "Terminal";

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
            }],
        }
    }

    /// Swaps the detach-window placeholder for the real moved record. Fails without
    /// consuming the record when the seed is missing, so the source rollback stays whole.
    pub(crate) fn replace_seeded_selected(
        &mut self,
        record: TabRecord,
    ) -> Result<SelectionTransition, TabRecord> {
        if self.order.ids() != [record.id] || self.records.len() != 1 {
            return Err(record);
        }
        let previous = self.records.pop().map(|seed| seed.root);
        let selected = record.root.clone();
        let focus = record.focus.clone();
        self.records.push(record);
        Ok(SelectionTransition {
            previous,
            selected,
            focus,
        })
    }

    /// Legacy direct-adopt constructor kept for the one restoration helper that still
    /// wraps an already-live record without a seeded window.
    pub(crate) fn from_seeded_detached_for_record(
        _mtm: MainThreadMarker,
        _frame: NSRect,
        record: TabRecord,
    ) -> Self {
        Self {
            order: TabOrder::from_single(record.id),
            records: vec![record],
        }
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

    #[must_use]
    pub(crate) fn state_snapshots(&self) -> Vec<TabStateSnapshot> {
        let selected = self.selected_id();
        self.order
            .ids()
            .iter()
            .zip(&self.records)
            .filter_map(|(id, record)| {
                debug_assert_eq!(*id, record.id, "tab records must follow visible order");
                (*id == record.id).then_some(record)
            })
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
        record: TabRecord,
    ) -> Result<SelectionTransition, TabRecord> {
        let previous = self.selected_root();
        let id = record.id;
        let selected = record.root.clone();
        let focus = record.focus.clone();
        let target = insertion.min(self.records.len());
        if !self.order.insert_selected(id, insertion) {
            return Err(record);
        }
        self.records.insert(target, record);
        Ok(SelectionTransition {
            previous,
            selected,
            focus,
        })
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
        for (index, (id, record)) in self.order.ids().iter().zip(&self.records).enumerate() {
            debug_assert_eq!(*id, record.id, "tab records must follow visible order");
            if *id != record.id {
                continue;
            }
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
