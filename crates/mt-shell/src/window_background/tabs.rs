//! Free-function API over one window's custom tabs: install, restore, select, rename and query.

use super::*;

/// Gives a terminal window its permanent content container.
pub fn install(window: &NSWindow, root: &NSView, mtm: MainThreadMarker) {
    let frame = NSRect::new(NSPoint::ZERO, root.frame().size);
    let window_title = window.title().to_string();
    let initial_title = if window_title == crate::view::DEFAULT_TITLE {
        String::new()
    } else {
        window_title
    };
    let content = WindowContentView::new(mtm, frame, root, initial_title);
    window.setContentView(Some(&content));
    sync_new_tab_admission(window);
    keep_titlebar_controls_above_content(window);
    crate::app::startup_mark("window content installed");
}

/// Seeds a fresh terminal window with the moved tab's stable identity before the
/// source controller is touched. The placeholder owns no pane or process; the real
/// record replaces it inside [`transfer_tab`], so a failed transfer closes an empty
/// window without touching the live source session.
pub(crate) fn prepare_detached_window(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    mtm: MainThreadMarker,
) -> bool {
    let frame = NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size);
    let content = WindowContentView::from_seeded_detached(mtm, frame, id);
    window.setContentView(Some(&content));
    sync_new_tab_admission(window);
    keep_titlebar_controls_above_content(window);
    content.layout_children();
    true
}

pub(crate) struct RestoredTabInstall {
    pub(crate) root: Retained<NSView>,
    pub(crate) title: String,
    pub(crate) rename: Option<String>,
    pub(crate) focus: Option<Retained<NSView>>,
}

/// Installs every decoded custom tab into one window before AppKit reveals it.
pub(crate) fn install_restored_tabs(
    window: &NSWindow,
    tabs: Vec<RestoredTabInstall>,
    selected: usize,
    mtm: MainThreadMarker,
) -> Option<()> {
    let frame = NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size);
    let tab_count = tabs.len();
    let header_height = HeaderVisibilityPolicy::current(tab_count, false)
        .desired_height(crate::settings_ui::zoom(), window.backingScaleFactor());
    let pane_frame = content_frames(frame, header_height).0;
    let records = tabs
        .into_iter()
        .map(|tab| RestoredTabRecord {
            pane_root: tab.root,
            title: tab.title,
            rename: tab.rename,
            focus: tab.focus,
        })
        .collect();
    let controller = TabController::from_restored(mtm, pane_frame, records, selected)?;
    let content = WindowContentView::new_with_tabs(mtm, frame, controller);
    window.setContentView(Some(&content));
    sync_new_tab_admission(window);
    keep_titlebar_controls_above_content(window);
    content.layout_children();
    let root = content.ivars().tabs.borrow().as_ref()?.selected_root()?;
    let focus = content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .and_then(TabController::selected_focus);
    activate_tab(window, &root, focus.as_deref());
    Some(())
}

/// One startup-only pass after AppKit has applied the archived frame. Hidden tabs defer
/// ordinary live-resize layout, but restoration ratios need their final bounds once.
pub(crate) fn layout_all_tabs_for_restoration(window: &NSWindow) {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return;
    };
    let pane_frame = content.bounds();
    if let Some(tabs) = content.ivars().tabs.borrow().as_ref() {
        tabs.set_all_root_frames(pane_frame);
    }
}

#[must_use]
pub(crate) fn tab_state_snapshots(window: &NSWindow) -> Vec<TabStateSnapshot> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content.remember_selected_focus();
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .map(TabController::state_snapshots)
        })
        .unwrap_or_default()
}

pub(super) fn keep_titlebar_controls_above_content(window: &NSWindow) {
    // A non-layer-backed wrapper around a layer-backed full-size TerminalView can make
    // AppKit flatten the titlebar host below the terminal subtree. The buttons still exist
    // and remain accessible, but their pixels disappear. Raising the button's immediate
    // host is insufficient because it lives several levels below NSThemeFrame; raise the
    // existing top-level titlebar branch instead. No controls or per-frame work are added.
    let Some(button) = window.standardWindowButton(NSWindowButton::CloseButton) else {
        return;
    };
    let Some(content) = window.contentView() else {
        return;
    };
    // SAFETY: Both views are owned by this live window and the retained results keep each
    // ancestor alive throughout the synchronous traversal.
    let Some(frame_view) = (unsafe { content.superview() }) else {
        return;
    };
    let Some(mut titlebar_branch) = (unsafe { button.superview() }) else {
        return;
    };
    loop {
        // SAFETY: `titlebar_branch` is retained and still belongs to the live window.
        let Some(parent) = (unsafe { titlebar_branch.superview() }) else {
            return;
        };
        if std::ptr::eq(&*parent, &*frame_view) {
            break;
        }
        titlebar_branch = parent;
    }
    // Reorder the existing frame-view branch instead of allocating another persistent
    // Core Animation layer. This keeps the opaque/Off window hierarchy as cheap as it
    // was while ensuring a full-size Metal content view cannot cover the controls.
    frame_view.addSubview_positioned_relativeTo(
        &titlebar_branch,
        NSWindowOrderingMode::Above,
        None,
    );
}

/// The pane/split tree under the stable window container.
#[must_use]
pub fn pane_root(window: &NSWindow) -> Option<Retained<NSView>> {
    let content = window.contentView()?;
    content
        .downcast_ref::<WindowContentView>()
        .and_then(WindowContentView::pane_root)
        .or(Some(content))
}

/// Stages a new outer pane root without replacing `NSWindow.contentView`.
#[must_use]
pub fn stage_pane_root(window: &NSWindow, root: &NSView) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    content.stage_pane_root(root);
    true
}

/// Stages a replacement root in the exact tab containing `owner`, including when that tab
/// is hidden. This prevents background split teardown from touching the selected tab.
#[must_use]
pub(crate) fn stage_pane_root_for_view(owner: &NSView, root: &NSView) -> bool {
    let Some(id) = crate::tab_controller::tab_id_for_view(owner) else {
        return false;
    };
    owner
        .window()
        .is_some_and(|window| stage_pane_root_in_tab(&window, id, root))
}

#[must_use]
pub(crate) fn stage_pane_root_in_tab(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    root: &NSView,
) -> bool {
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.stage_tab_pane_root(id, root))
}

pub(crate) fn remember_tab_focus(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    focus: &NSView,
) -> bool {
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow_mut()
                .as_mut()
                .map(|tabs| tabs.remember_focus(id, focus))
        })
        .unwrap_or(false)
}

/// Adds and selects one custom tab inside an existing terminal window.
#[must_use]
#[doc(hidden)]
pub fn append_tab(
    window: &NSWindow,
    root: &NSView,
    mtm: MainThreadMarker,
    initial_title: &str,
) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.append_tab(root, mtm, initial_title))
}

/// Selects a custom tab by its current visible order.
#[must_use]
#[doc(hidden)]
pub fn select_tab(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.select_tab(index))
}

/// Opens the window-scoped, lazily constructed native list of every custom tab.
/// Also the keyboard path for moves: each row carries the same Move submenu as the
/// pointer context menu, so no visible chevron or drag is required.
#[must_use]
pub(crate) fn show_all_tabs(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.show_all_tabs())
}

/// The one meaningful local-tab-bar action for a window. A tab strip that is required by
/// multiple tabs or the global setting must not accept a click that only changes what a
/// later, single-tab window will look like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SingleTabVisibilityMenuState {
    Show,
    Hide,
    Required,
}

impl SingleTabVisibilityMenuState {
    #[cfg(test)]
    pub(super) fn for_window(
        tab_count: usize,
        always_show_tabs: bool,
        force_show_tabs: bool,
    ) -> Self {
        Self::for_policy(HeaderVisibilityPolicy::new(
            tab_count,
            always_show_tabs,
            force_show_tabs,
        ))
    }

    fn for_policy(policy: HeaderVisibilityPolicy) -> Self {
        if policy.tab_bar_required() {
            Self::Required
        } else if policy.tabs_visible() {
            Self::Hide
        } else {
            Self::Show
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Show => "Show Tab Bar",
            Self::Hide | Self::Required => "Hide Tab Bar",
        }
    }
}

/// Returns the contextual local-tab-bar action for this window. It reads only the window's
/// controller and the shared setting; no tab roots are walked during menu validation.
#[must_use]
pub(crate) fn single_tab_visibility_menu_state(
    window: &NSWindow,
) -> Option<SingleTabVisibilityMenuState> {
    let content = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())?;
    let tab_count = content.ivars().tabs.borrow().as_ref()?.len();
    let policy = HeaderVisibilityPolicy::new(
        tab_count,
        content.ivars().always_show_tabs.get(),
        content.ivars().force_show_single_tab.get(),
    );
    Some(SingleTabVisibilityMenuState::for_policy(policy))
}

/// Updates Window ▸ Tab Bar's contextual label and enabled state. This runs only during
/// AppKit menu validation, so creating the short NSString does not touch rendering or pointer
/// paths.
pub(crate) fn validate_single_tab_visibility_menu_item(
    window: &NSWindow,
    item: &objc2_app_kit::NSMenuItem,
) -> bool {
    let Some(state) = single_tab_visibility_menu_state(window) else {
        return false;
    };
    item.setTitle(&NSString::from_str(state.title()));
    state != SingleTabVisibilityMenuState::Required
}

/// Toggles the per-window single-tab strip without touching the global `Always show tabs`
/// setting. Returns false when a required tab bar must stay visible or the window is stale.
pub(crate) fn toggle_single_tab_visibility(window: &NSWindow) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let Some(state) = single_tab_visibility_menu_state(window) else {
        return false;
    };
    let enabled = match state {
        SingleTabVisibilityMenuState::Show => true,
        SingleTabVisibilityMenuState::Hide => false,
        SingleTabVisibilityMenuState::Required => return false,
    };
    content.ivars().force_show_single_tab.set(enabled);
    {
        let tabs = content.ivars().tabs.borrow();
        if let (Some(header), Some(tabs)) = (content.ivars().header.borrow().clone(), tabs.as_ref())
        {
            header.set_force_show_tabs(enabled);
            header.controller_changed_forced(window, tabs);
        }
    }
    content.layout_children();
    true
}

/// Selects the exact stable identity captured by an overflow menu or asynchronous UI.
#[must_use]
pub(crate) fn select_tab_id(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.select_tab_id(id))
}

#[must_use]
pub(crate) fn reorder_tab(window: &NSWindow, source: usize, insertion: usize) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.reorder_tab(source, insertion))
}

#[must_use]
pub(crate) fn select_last_tab(window: &NSWindow) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let Some(last) = content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .and_then(|tabs| tabs.len().checked_sub(1))
    else {
        return false;
    };
    content.select_tab(last)
}

#[must_use]
pub(crate) fn tab_pane_root(view: &NSView) -> Option<Retained<NSView>> {
    let mut cursor = Some(view.retain());
    while let Some(candidate) = cursor {
        if let Some(root) = candidate.downcast_ref::<crate::tab_controller::TabRootView>() {
            return root.pane_root();
        }
        cursor = unsafe { candidate.superview() };
    }
    None
}

/// Returns the stable identity of the custom tab containing `view`.
#[must_use]
pub(crate) fn tab_id_for_view(view: &NSView) -> Option<crate::tab_model::TabId> {
    crate::tab_controller::tab_id_for_view(view)
}

/// The custom-tab facts one 20 Hz model-pump iteration needs. Resolving them together is
/// load-bearing for many-tab idle CPU: split ancestry and controller ownership are walked
/// once, not once each for caret, pane count, identity and title ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TabPumpContext {
    pub(crate) id: crate::tab_model::TabId,
    pub(crate) selected: bool,
    pub(crate) pane_count: usize,
    pub(crate) owns_title: bool,
}

/// Hidden panes never own the caret, so counting every terminal in their split tree would
/// be pure overhead. Keep this decision as a tiny pure helper so the 20 Hz hot-path invariant
/// has a regression test without requiring AppKit instrumentation.
#[inline]
pub(super) fn pane_count_for_model_pump(
    selected: bool,
    count_selected: impl FnOnce() -> usize,
) -> usize {
    if selected { count_selected().max(1) } else { 1 }
}

/// Resolves custom-tab membership and title ownership in one bounded ancestry walk.
///
/// The selected tab follows the real first responder exactly. Hidden tabs have no window
/// first responder of their own, so their last remembered pane remains the title owner and
/// may continue publishing OSC/CWD changes into that tab's retained label. This restores
/// the useful native-tab behaviour without letting a background tab overwrite the public
/// title of the shared `NSWindow`.
#[must_use]
pub(crate) fn tab_pump_context(view: &NSView) -> Option<TabPumpContext> {
    let root = crate::tab_controller::tab_root_for_view(view)?;
    let id = root.id();
    let window = view.window()?;
    let content = window.contentView()?.downcast::<WindowContentView>().ok()?;
    let (selected, hidden_owns_title) = {
        let tabs = content.ivars().tabs.borrow();
        let tabs = tabs.as_ref()?;
        let selected = tabs.is_selected(id);
        (selected, !selected && tabs.focus_is(id, view))
    };
    let pane_count = pane_count_for_model_pump(selected, || {
        root.pane_root()
            .as_deref()
            .map(count_terminals)
            .unwrap_or(1)
    });
    let owns_title = if selected {
        window.firstResponder().is_some_and(|responder| {
            responder
                .downcast_ref::<TerminalView>()
                .is_some_and(|pane| {
                    let pane: &NSView = pane;
                    std::ptr::eq(pane, view)
                })
        })
    } else {
        hidden_owns_title
    };
    Some(TabPumpContext {
        id,
        selected,
        pane_count,
        owns_title,
    })
}

/// The window-owned custom header's reserved height for one terminal pane.
///
/// A custom tab root remains full-size so its existing Metal renderer supplies the
/// header substrate. Only panes touching that root's top edge reserve the band; lower
/// split leaves must not lose another terminal row. This is intentionally separate from
/// the AppKit `contentLayoutRect` inset tracked by `TerminalView`.
#[must_use]
pub(crate) fn custom_header_reservation(view: &NSView) -> Option<f64> {
    crate::tab_controller::tab_root_for_view(view)?;
    let window = view.window()?;
    let content = window.contentView()?.downcast::<WindowContentView>().ok()?;
    Some(content.desired_header_height(&window))
}

#[must_use]
pub(crate) fn select_tab_relative(window: &NSWindow, delta: isize) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    content.remember_selected_focus();
    let transition = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        let Some(tabs) = tabs.as_mut() else {
            return false;
        };
        tabs.select_relative(delta)
    };
    let Some(transition) = transition else {
        return false;
    };
    content.present_selection(window, transition, false, false);
    crate::app::invalidate_window_restoration(window);
    true
}

/// Updates the per-tab shell title. Returns true when the view belongs to a custom tab;
/// the custom path also owns the public NSWindow title and applies a pinned rename there.
#[must_use]
pub(crate) fn update_tab_title(view: &NSView, title: &str) -> bool {
    let Some(id) = crate::tab_controller::tab_id_for_view(view) else {
        return false;
    };
    let Some(window) = view.window() else {
        return false;
    };
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let (stored_changed, label_changed, selected) = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        let Some(tabs) = tabs.as_mut() else {
            return false;
        };
        let (stored_changed, label_changed) = tabs.set_title(id, title);
        (stored_changed, label_changed, tabs.is_selected(id))
    };
    if label_changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(&window, tabs);
    }
    // A pinned rename already owns the public title. Underlying OSC title churn must
    // still be retained for later rename removal/restoration, but must not repeatedly
    // allocate an NSString and reassign the unchanged NSWindow title.
    if selected && label_changed {
        content.sync_public_window_title();
    }
    if stored_changed {
        crate::app::invalidate_window_restoration(&window);
    }
    true
}

/// Publishes one pane's protocol activity edge into its owning tab. The renderer revision
/// makes the 20 Hz unchanged path allocation-free and prevents an acknowledged failure
/// from being reasserted until the terminal emits another real boundary. Success remains
/// visible briefly even in the foreground, then the header fades it without model churn.
pub(crate) fn update_tab_activity(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    owner: usize,
    snapshot: mt_gpu::TabActivitySnapshot,
    selected: bool,
) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let changed = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        tabs.as_mut().is_some_and(|tabs| {
            tabs.set_activity(id, owner, snapshot, selected && window.isKeyWindow())
        })
    };
    if changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(window, tabs);
    }
    changed
}

pub(crate) fn forget_tab_activity_source(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    owner: usize,
) {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return;
    };
    let changed = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        tabs.as_mut()
            .is_some_and(|tabs| tabs.forget_activity_source(id, owner))
    };
    if changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(window, tabs);
    }
}

pub(crate) fn expire_succeeded_tab_activities(
    window: &NSWindow,
    now: std::time::Instant,
    lifetime: std::time::Duration,
) {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return;
    };
    let changed = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        tabs.as_mut()
            .is_some_and(|tabs| tabs.expire_succeeded_activity(now, lifetime))
    };
    if changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(window, tabs);
    }
}

#[must_use]
pub(crate) fn tab_label(window: &NSWindow, id: crate::tab_model::TabId) -> Option<String> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.label(id))
}

pub(crate) fn rename_selected_tab(window: &NSWindow, name: Option<&str>) -> bool {
    let Some(id) = selected_tab_id(window) else {
        return false;
    };
    rename_tab(window, id, name)
}

pub(crate) fn rename_tab(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    name: Option<&str>,
) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let changed = content
        .ivars()
        .tabs
        .borrow_mut()
        .as_mut()
        .is_some_and(|tabs| tabs.rename(id, name));
    if changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(window, tabs);
    }
    if changed && selected_tab_id(window) == Some(id) {
        content.sync_public_window_title();
    }
    if changed {
        crate::app::invalidate_window_restoration(window);
    }
    changed
}

#[must_use]
pub(crate) fn tab_content_rect(window: &NSWindow) -> Option<NSRect> {
    let content = window.contentView()?.downcast::<WindowContentView>().ok()?;
    Some(NSRect::new(
        NSPoint::ZERO,
        content
            .ivars()
            .tabs
            .borrow()
            .as_ref()?
            .selected_root()?
            .bounds()
            .size,
    ))
}

#[must_use]
#[doc(hidden)]
pub fn tab_count(window: &NSWindow) -> usize {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .map(TabController::len)
        })
        .unwrap_or(0)
}

/// Refreshes the header's cached New Tab state after a tab/pane/sheet boundary.
/// Capacity walks remain on these discrete mutations and never enter draw or mouse-move.
pub(crate) fn sync_new_tab_admission(window: &NSWindow) {
    crate::tabbar::advance_new_tab_admission_revision();
    let enabled = !crate::close::confirmation_pending()
        && window.attachedSheet().is_none()
        && crate::window_restore::can_add_single_pane_tab(window);
    if let Some(header) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
    {
        header.set_new_tab_enabled(enabled);
    }
}

#[must_use]
pub(crate) fn selected_tab_id(window: &NSWindow) -> Option<crate::tab_model::TabId> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.selected_id())
}

#[must_use]
pub(crate) fn tab_id_at(window: &NSWindow, index: usize) -> Option<crate::tab_model::TabId> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.id_at(index))
}

#[must_use]
pub(crate) fn tab_ids(window: &NSWindow) -> Vec<crate::tab_model::TabId> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .map(|tabs| tabs.ids().to_vec())
        })
        .unwrap_or_default()
}

/// Borrowed stable-ID membership for drag validation. Unlike `tab_ids`, this does not
/// copy the complete order on every native dragging update.
#[must_use]
pub(crate) fn contains_tab_id(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    tab_index(window, id).is_some()
}

/// Borrowed current index for one stable identity.
#[must_use]
pub(crate) fn tab_index(window: &NSWindow, id: crate::tab_model::TabId) -> Option<usize> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .and_then(|tabs| tabs.ids().iter().position(|candidate| *candidate == id))
        })
}

#[must_use]
pub(crate) fn tab_pane_count(window: &NSWindow) -> usize {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            let tabs = content.ivars().tabs.borrow();
            let tabs = tabs.as_ref()?;
            Some(
                tabs.ids()
                    .iter()
                    .filter_map(|id| tabs.root(*id))
                    .map(|root| count_terminals(&root))
                    .sum(),
            )
        })
        .unwrap_or(0)
}

#[must_use]
pub(crate) fn tab_panes(
    window: &NSWindow,
    id: crate::tab_model::TabId,
) -> Vec<Retained<TerminalView>> {
    let Some(root) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.root(id))
    else {
        return Vec::new();
    };
    let mut panes = Vec::new();
    collect_terminals(&root, &mut panes);
    panes
}

#[must_use]
pub(crate) fn is_selected_tab_view(view: &NSView) -> bool {
    let Some(id) = crate::tab_controller::tab_id_for_view(view) else {
        return true;
    };
    let Some(window) = view.window() else {
        return false;
    };
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.selected_id())
        == Some(id)
}

/// Repaints the one lightweight header per terminal window when Sparkle's cached badge
/// state changes. This is an event edge, not a polling path.
pub(crate) fn repaint_tab_header_update_badges() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    for window in NSApplication::sharedApplication(mtm).windows() {
        let Some(content) = window
            .contentView()
            .and_then(|view| view.downcast::<WindowContentView>().ok())
        else {
            continue;
        };
        if let Some(header) = content.ivars().header.borrow().as_ref() {
            header.invalidate();
        }
    }
}
