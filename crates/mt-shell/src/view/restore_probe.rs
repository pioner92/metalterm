//! Debug-only witnesses for the custom-tab restore presentation contract.
//!
//! `tests/tab_switch_presentation.rs` reads them. A restore frame must be presented inside
//! the Core Animation transaction that unhides its tab: before `SelectionHandoff` the unhide
//! was flushed on its own and the window flashed its bare layer background.
#![cfg(debug_assertions)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use objc2::DefinedClass;

use super::TerminalView;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RestoreFrames {
    transactional: u32,
    asynchronous: u32,
    failed: u32,
}

static FRAMES: Mutex<BTreeMap<u64, RestoreFrames>> = Mutex::new(BTreeMap::new());

pub(super) fn record(pane: u64, submitted: bool, transactional: bool) {
    let mut frames = FRAMES.lock().unwrap_or_else(|poison| poison.into_inner());
    let entry = frames.entry(pane).or_default();
    match (submitted, transactional) {
        (false, _) => entry.failed += 1,
        (true, true) => entry.transactional += 1,
        (true, false) => entry.asynchronous += 1,
    }
}

impl TerminalView {
    /// `(transactional, asynchronous, failed)` restore frames this pane has submitted.
    #[doc(hidden)]
    pub fn restore_frames_for_test(&self) -> (u32, u32, u32) {
        let frames = FRAMES.lock().unwrap_or_else(|poison| poison.into_inner());
        let entry = frames
            .get(&self.ivars().pane_sequence)
            .copied()
            .unwrap_or_default();
        (entry.transactional, entry.asynchronous, entry.failed)
    }

    #[doc(hidden)]
    pub fn presents_with_transaction_for_test(&self) -> bool {
        self.ivars().layer.borrow().presentsWithTransaction()
    }

    /// Current depth of the unfocused-split wash this pane would draw.
    #[doc(hidden)]
    pub fn unfocused_wash_for_test(&self) -> f32 {
        self.ivars()
            .renderer
            .borrow()
            .unfocused_wash_alpha_for_test(super::current_time())
    }
}
