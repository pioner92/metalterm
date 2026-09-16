//! Moving one live tab between two terminal windows as a single ownership transaction.

use super::*;

/// Moves one live tab between two terminal windows in the same process.
///
/// The transaction is atomic from the caller's view: the source keeps its exact record
/// when the destination rejects it, and an already-extracted record is reinserted at
/// its original source slot before failure is reported. The moved tab keeps its stable
/// ID, pane tree, renderer/layer identity and focus; no shell is recreated and no close
/// confirmation is presented for the preserved session. An emptied source window closes
/// only after the destination has attached and activated the tab.
#[must_use]
pub(crate) fn transfer_tab(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
    insertion: usize,
) -> bool {
    transfer_tab_into(source, id, destination, insertion, false)
}

/// Detach variant of [`transfer_tab`]: the destination controller was seeded with the
/// moved stable ID before the source is touched, so the extracted record lands on an
/// already-reserved identity instead of allocating a duplicate order entry.
#[must_use]
pub(crate) fn transfer_tab_into_seeded(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
) -> bool {
    transfer_tab_into(source, id, destination, 0, true)
}

pub(super) struct TransferPreflight {
    source_content: Retained<WindowContentView>,
    destination_content: Retained<WindowContentView>,
    source_index: usize,
}

/// Checks the exact non-seeded transfer transaction without mutating either window.
/// Menu target discovery uses this same preflight as the eventual action, so a full
/// destination is not offered as a move target that can only fail when selected.
#[must_use]
pub(crate) fn can_transfer_tab(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
) -> bool {
    transfer_tab_preflight(source, id, destination, false).is_some()
}

pub(super) fn transfer_tab_preflight(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
    seeded_destination: bool,
) -> Option<TransferPreflight> {
    if std::ptr::eq(source, destination)
        || crate::close::confirmation_pending()
        || !crate::app::live_terminal_window(source)
        || (!seeded_destination && !crate::app::live_terminal_window(destination))
        || source.attachedSheet().is_some()
        || destination.attachedSheet().is_some()
    {
        return None;
    }
    let source_content = source.contentView()?.downcast::<WindowContentView>().ok()?;
    let destination_content = destination
        .contentView()?
        .downcast::<WindowContentView>()
        .ok()?;
    let (source_index, moved_root) = {
        let source_tabs = source_content.ivars().tabs.borrow();
        let source_tabs = source_tabs.as_ref()?;
        let source_index = source_tabs
            .ids()
            .iter()
            .position(|candidate| *candidate == id)?;
        let moved_root = source_tabs.root(id)?.pane_root()?;
        (source_index, moved_root)
    };
    let destination_identity_valid = {
        let destination_tabs = destination_content.ivars().tabs.borrow();
        let destination_tabs = destination_tabs.as_ref()?;
        if seeded_destination {
            destination_tabs.ids().contains(&id)
        } else {
            let source_tabs = source_content.ivars().tabs.borrow();
            source_tabs.as_ref().is_some_and(|source_tabs| {
                crate::tab_model::TabOrder::can_transfer(
                    source_tabs.ids(),
                    destination_tabs.ids(),
                    false,
                    id,
                )
            })
        }
    };
    if !destination_identity_valid
        || !crate::window_restore::can_admit_live_tab(destination, &moved_root, seeded_destination)
    {
        return None;
    }
    Some(TransferPreflight {
        source_content,
        destination_content,
        source_index,
    })
}

pub(super) fn transfer_tab_into(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
    insertion: usize,
    seeded_destination: bool,
) -> bool {
    let Some(preflight) = transfer_tab_preflight(source, id, destination, seeded_destination)
    else {
        return false;
    };
    let TransferPreflight {
        source_content,
        destination_content,
        source_index,
    } = preflight;
    let Some((record, was_selected)) = source_content.extract_tab(source_index, true) else {
        return false;
    };
    let destination_len = destination_content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .map_or(0, TabController::len);
    let insertion = if seeded_destination {
        0
    } else {
        crate::tab_model::TabOrder::clamp_insertion(insertion, destination_len)
    };
    if let Err(record) = destination_content.adopt_tab_seeded(record, insertion, seeded_destination)
    {
        // The tab was already detached from the source view hierarchy. Restore it at
        // its original slot so a cancelled transfer never loses a live session.
        if let Err(orphan) = source_content.reinsert_rolled_back(record, source_index, was_selected)
        {
            // Unreachable while preflight holds, but an orphaned wrapper must still end its
            // panes' sessions and display sources rather than drop them without teardown.
            crate::diag::log(format_args!(
                "tabs: rollback could not reinsert tab {:016x}; closing its panes",
                orphan.id.raw()
            ));
            let mut panes = Vec::new();
            collect_terminals(&orphan.root, &mut panes);
            for pane in &panes {
                pane.teardown_custom_tab();
            }
        }
        return false;
    }
    if was_selected {
        // Extraction is reversible until adoption succeeds. Only now is the neighbour's
        // automatic selection durable and therefore allowed to acknowledge its status.
        source_content.acknowledge_selected_tab_activity(source);
    }
    // `activate_tab` installs the destination pane as first responder, but it cannot
    // make a background or miniaturized NSWindow visible. Complete the user-visible move
    // before an emptied source is allowed to close so keyboard focus never falls through
    // to an unrelated window while the transferred live session remains hidden.
    if destination.isMiniaturized() {
        destination.deminiaturize(None);
    }
    destination.makeKeyAndOrderFront(None);
    // Extraction already removed the record from the source hierarchy. Reaching here
    // means the destination owns and shows it, so only an emptied source may close —
    // and only without the destructive-close sheet, since no session was terminated.
    sync_new_tab_admission(source);
    crate::app::invalidate_window_restoration(source);
    let source_empty = source_content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .is_none_or(|tabs| tabs.len() == 0);
    if source_empty {
        crate::app::release_window(source.windowNumber());
        source.close();
        crate::app::invalidate_window_restoration(destination);
        return true;
    }
    crate::app::invalidate_window_restoration(destination);
    true
}
