//! Actions shared by the custom tab header and the terminal window subclass.
//!
//! The previous native-strip integration walked AppKit's private `NSTabBar` hierarchy
//! from every 20 Hz model pump to append `Rename Tab…`. The window-owned custom header
//! builds its own short-lived context menu for the exact clicked tab, so no private class
//! lookup, polling cache, or persistent menu object remains.

use objc2::MainThreadOnly;
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSTextField, NSWindow};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

pub(crate) const RENAME_TITLE: &str = "Rename Tab…";

/// Asks for a name, starting from what the tab reads now.
fn ask_for_name(mtm: MainThreadMarker, current: &str) -> Option<String> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Rename Tab"));
    alert.setInformativeText(&NSString::from_str(
        "Leave the name empty to show the folder again.",
    ));
    alert.addButtonWithTitle(&NSString::from_str("Rename"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));

    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(260.0, 24.0)),
    );
    field.setStringValue(&NSString::from_str(current));
    field.setSelectable(true);
    alert.setAccessoryView(Some(&field));
    alert.window().setInitialFirstResponder(Some(&field));

    (alert.runModal() == NSAlertFirstButtonReturn).then(|| field.stringValue().to_string())
}

/// Pins `name` to the selected stable custom-tab ID, or gives that tab back to its live
/// shell title when blank. The header is invalidated only on the actual rename edge.
pub fn apply_rename(window: &NSWindow, name: &str) {
    let name = name.trim();
    let _ =
        crate::window_background::rename_selected_tab(window, (!name.is_empty()).then_some(name));
}

fn apply_rename_to(window: &NSWindow, id: crate::tab_model::TabId, name: &str) {
    let name = name.trim();
    let _ = crate::window_background::rename_tab(window, id, (!name.is_empty()).then_some(name));
}

/// Runs the modal prompt for one captured stable identity. Selection may change while the
/// alert is open; accepting still renames that exact tab, or safely does nothing if it was
/// closed/detached.
pub(crate) fn rename_tab(mtm: MainThreadMarker, window: &NSWindow, id: crate::tab_model::TabId) {
    let _ = rename_tab_with_prompt(window, id, |current| ask_for_name(mtm, current));
}

/// Keeps the captured identity on both sides of a potentially re-entrant modal prompt.
/// AppKit may deliver focus, selection, close, or detach events while `prompt` is running.
fn rename_tab_with_prompt(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    prompt: impl FnOnce(&str) -> Option<String>,
) -> bool {
    let Some(current) = crate::window_background::tab_label(window, id) else {
        return false;
    };
    let Some(name) = prompt(&current) else {
        return false;
    };
    apply_rename_to(window, id, &name);
    true
}

#[cfg(debug_assertions)]
pub(crate) fn rename_tab_with_prompt_for_probe(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    prompt: impl FnOnce(&str) -> Option<String>,
) -> bool {
    rename_tab_with_prompt(window, id, prompt)
}

/// `Rename Tab…` as received by the clicked tab's `TerminalWindow`.
pub(crate) fn rename_window(mtm: MainThreadMarker, window: &NSWindow) {
    let Some(id) = crate::window_background::selected_tab_id(window) else {
        return;
    };
    rename_tab(mtm, window, id);
}

#[cfg(test)]
mod tests {
    use super::RENAME_TITLE;

    #[test]
    fn the_item_promises_a_dialog_with_a_real_ellipsis() {
        assert!(RENAME_TITLE.ends_with('…'));
        assert!(!RENAME_TITLE.ends_with("..."));
    }
}
