//! Removing authorized tabs, singly or as one batch, and the startup-settle deferral.

use super::*;

/// Gives an untouched integrated shell one bounded chance to finish transient startup
/// helpers before close risk is sampled. The stable TabId survives selection changes;
/// duplicate Cmd-W delivery coalesces instead of queueing duplicate close decisions.
pub(crate) fn defer_startup_tab_close(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    {
        let mut pending = content.ivars().deferred_startup_closes.borrow_mut();
        if pending.contains(&id) {
            return true;
        }
        pending.push(id);
    }
    unsafe {
        let _: () = msg_send![
            &*content,
            performSelector: sel!(retryDeferredStartupTabClose),
            withObject: std::ptr::null::<objc2::runtime::AnyObject>(),
            afterDelay: 0.25f64,
        ];
    }
    true
}

/// Removes the selected custom tab after close policy has authorized the transaction.
/// Returns false for the last tab: its caller must use the ordinary window-close path.
#[must_use]
#[doc(hidden)]
pub fn close_selected_tab(window: &NSWindow) -> bool {
    let Some(id) = selected_tab_id(window) else {
        return false;
    };
    close_tab(window, id)
}

/// Removes one exact stable tab after close policy has authorized the transaction.
#[must_use]
pub(crate) fn close_tab(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    close_tabs(window, &[id]) == 1
}

/// Completes a close that was already authorized for one stable tab identity.
///
/// A confirmation sheet may stay open while another tab exits. The captured target must
/// still close if it became the sole survivor, but an already-vanished target must never
/// cause the remaining tab or window to close.
pub(crate) fn close_authorized_tab(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    let count = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            let tabs = content.ivars().tabs.borrow();
            let tabs = tabs.as_ref()?;
            tabs.ids().contains(&id).then_some(tabs.len())
        });
    match count {
        None => false,
        Some(1) => {
            window.close();
            true
        }
        Some(_) => close_tab(window, id),
    }
}

/// Completes one already-authorized batch against the identities that still exist.
///
/// If every current tab belongs to the captured batch, the authorization now covers the
/// whole window and must close it. Tabs created after the sheet opened are absent from the
/// captured set and therefore always survive.
pub(crate) fn close_authorized_tabs(window: &NSWindow, ids: &[crate::tab_model::TabId]) -> usize {
    let current = tab_ids(window);
    let live: Vec<_> = ids
        .iter()
        .copied()
        .filter(|id| current.contains(id))
        .collect();
    if live.is_empty() {
        return 0;
    }
    if live.len() == current.len() {
        let count = live.len();
        window.close();
        return count;
    }
    close_tabs(window, &live)
}

/// Removes several exact tabs as one visual and lifecycle transaction. This is used by
/// “Close Other Tabs” so survivors slide once, focus changes at most once, and the header
/// never exposes intermediate orders.
#[must_use]
pub(crate) fn close_tabs(window: &NSWindow, ids: &[crate::tab_model::TabId]) -> usize {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return 0;
    };
    if content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .is_none_or(|tabs| tabs.len() <= 1)
    {
        return 0;
    }
    content.remember_selected_focus();
    let (removed, selected, focus, selection_changed) = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        let Some(tabs) = tabs.as_mut() else {
            return 0;
        };
        let previous = tabs.selected_id();
        let mut removed = Vec::with_capacity(ids.len().min(tabs.len().saturating_sub(1)));
        for id in ids.iter().copied() {
            if tabs.len() <= 1 {
                break;
            }
            if let Some(transition) = tabs.remove(id) {
                removed.push(transition.removed);
            }
        }
        let selection_changed = previous != tabs.selected_id();
        (
            removed,
            tabs.selected_root(),
            tabs.selected_focus(),
            selection_changed,
        )
    };
    if removed.is_empty() {
        return 0;
    }
    // Removal and the neighbour's first restored frame share one commit; flushing the
    // removal on its own left the window on its bare layer background in between.
    let handoff = selected
        .as_deref()
        .filter(|_| selection_changed)
        .map(|root| SelectionHandoff::begin(root));
    for root in &removed {
        // Make a closing selected tab unselected before releasing its drawable.
        sync_terminals(root);
        let mut closing = Vec::new();
        collect_terminals(root, &mut closing);
        for pane in &closing {
            pane.teardown_custom_tab();
        }
        root.removeFromSuperview();
    }
    if let Some(selected) = selected {
        selected.setHidden(false);
        content.layout_children_forcing(selection_changed);
        drop(handoff);
        if selection_changed {
            restore_tab_focus(window, &selected, focus.as_deref());
            content.sync_public_window_title();
        }
        sync_terminals(&selected);
    }
    let removed_count = removed.len();
    sync_new_tab_admission(window);
    crate::app::invalidate_window_restoration(window);
    removed_count
}
