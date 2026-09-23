//! The two Core Animation transactions that put a tab root on screen together with its
//! first full-size frame: a newly created tab, and an existing tab being selected again.

use objc2::Message;
use objc2::rc::Retained;
use objc2_app_kit::NSView;
use objc2_quartz_core::CATransaction;

use super::collect_terminals;
use crate::view::TerminalView;

/// Panic-safe ownership of the one Core Animation transaction used to publish a new tab.
/// A failed or unwinding handoff restores the old visible hierarchy and always returns
/// the CAMetalLayer to ordinary command-buffer presentation.
pub(super) struct TabHandoffTransaction {
    pane: Retained<TerminalView>,
    incoming: Retained<NSView>,
    previous: Option<Retained<NSView>>,
    open: bool,
}

impl TabHandoffTransaction {
    pub(super) fn begin(pane: &TerminalView, incoming: &NSView, previous: Option<&NSView>) -> Self {
        pane.set_tab_handoff_transactional(true);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        Self {
            pane: pane.retain(),
            incoming: incoming.retain(),
            previous: previous.map(NSView::retain),
            open: true,
        }
    }

    pub(super) fn finish(&mut self, publish: bool) {
        if !self.open {
            return;
        }
        self.incoming.setHidden(!publish);
        if let Some(previous) = self.previous.as_ref() {
            previous.setHidden(publish);
        }
        CATransaction::commit();
        self.open = false;
        self.pane.set_tab_handoff_transactional(false);
    }
}

impl Drop for TabHandoffTransaction {
    fn drop(&mut self) {
        self.finish(false);
    }
}

/// One Core Animation commit for an existing tab root becoming visible.
///
/// A hidden pane's layer still holds the transparent 1x1 surfaces its drawable retirement
/// presented, and the restore frame is encoded only when the forced layout expands it. With
/// the unhide flushed on its own and that frame presented asynchronously, the window showed
/// the bare layer background — the whole substrate, header band included — until the first
/// display-link frame reached the screen, 65–80 ms later on every measured switch. Here
/// every incoming pane presents into the open transaction (`Present::Deferred` under
/// `presentsWithTransaction`), so the outgoing hide or removal, the unhide and the first
/// full-size contents commit together. Observed on a 1-2-3-2-1 walk in the release app:
/// the flash is gone by eye, yet Metal still reports the restore frame as never presented
/// (`presentedTime` 0) and the first display-link frame still reaches the screen 65–80 ms
/// after the switch. Why the compositor holds that frame back is not established, so do
/// not read a dropped restore frame as this regression; `tests/tab_switch_presentation.rs`
/// guards the transaction contract instead. The steady state returns to command-buffer
/// presentation as soon as the commit is issued.
///
/// Panes own their layers for life, so no ordering between the outgoing suspension and
/// the incoming exposure is needed any more; the old separate flush existed for the time
/// one live layer was handed from tab to tab.
pub(super) struct SelectionHandoff {
    panes: Vec<Retained<TerminalView>>,
    open: bool,
}

impl SelectionHandoff {
    pub(super) fn begin(incoming: &NSView) -> Self {
        let mut panes = Vec::new();
        collect_terminals(incoming, &mut panes);
        for pane in &panes {
            pane.set_tab_handoff_transactional(true);
        }
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        Self { panes, open: true }
    }

    pub(super) fn commit(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        if !std::mem::replace(&mut self.open, false) {
            return;
        }
        CATransaction::commit();
        for pane in &self.panes {
            pane.set_tab_handoff_transactional(false);
        }
    }
}

impl Drop for SelectionHandoff {
    fn drop(&mut self) {
        self.finish();
    }
}
