//! `Rename Tab…` on a native tab's own context menu.
//!
//! The tab strip is AppKit's, not this app's: `NSWindowTab` exposes `title`, `toolTip` and
//! `accessoryView`, and nothing at all about menus. So whether the item the owner asked for
//! is reachable was measured before any of this was written, by
//! `examples/tab_menu_probe.rs`. What it found, and what everything below rests on:
//!
//! * `NSTabButton` and `NSTabBar` both override `menuForEvent:` and ignore the view's own
//!   `menu` property, so the documented way of giving a view a context menu does nothing
//!   here — that is why this module goes at the menu object instead of at the view.
//! * `menuForEvent:` hands back the **same `NSMenu` instance** on every call, shared by the
//!   whole tab bar, and an item appended to it survives and comes back on the next call. So
//!   the item is installed once, with public API only and no swizzling.
//! * That instance **outlives the bar**. Closing a group down to one window destroys the
//!   tab bar; a new tab rebuilds it, and the menu that comes back is the same object with
//!   the item still on it (same pointer, measured). Which is what makes the `DONE` cache
//!   below safe: a window that has been installed for never needs installing again.
//! * `NSWindowTab::setTitle:` sets the tab's label *independently* of the window's title,
//!   and the label survives later `setTitle:` calls on the window. A rename is therefore a
//!   pin that `view::sync_window_title` cannot stomp, and that path needed no change at all.
//! * `setTitle(nil)` puts the label back under the window title — which is how an empty
//!   name clears a rename and gives the tab back to the folder.
//! * **AppKit retargets every item in that menu — ours included — to the window of the tab
//!   button that was right-clicked.** Measured: right-clicking the left tab sets our item's
//!   target to the left window, the right tab to the right window. This is why the item first
//!   shipped *grey*: an `NSWindow` does not answer `renameTab:`, so automatic validation
//!   disabled it. It is also a gift — the target *is* the clicked tab, so the window subclass
//!   below answers the action with `self` already being the right window, and no hit-testing
//!   of pointer coordinates against tab buttons is needed at all.
//!
//! Every one of those is behaviour, not contract. If a future macOS changes any of it, the
//! failure is that the item does not appear: nothing here forces a menu to exist, and every
//! step is an `Option` that gives up quietly.

use std::cell::RefCell;
use std::ffi::CStr;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadOnly, Message, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSEvent, NSEventModifierFlags, NSEventType, NSMenuItem,
    NSTextField, NSView, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

/// The item's title. Also its identity — the install is idempotent because it looks for
/// this string in the menu before adding anything.
const RENAME_TITLE: &str = "Rename Tab…";

/// The private AppKit class this module recognises by name. Private, so it is matched rather
/// than imported, and a lookup that fails simply finds nothing.
const TAB_BAR: &CStr = c"NSTabBar";

thread_local! {
    /// Per window number, the tab bar this app last installed the item into — as a bare
    /// pointer, only ever compared, never dereferenced.
    ///
    /// Not simply "this window is done", which was the first version and was wrong: the menu
    /// belongs to the **group**, not the app (measured — two independent groups get two
    /// different `NSMenu`s). `Move Tab to New Window` is right there on the menu, so a window
    /// really does change groups, and a window marked done for its old group's menu would
    /// never install into its new one. Keyed on the bar instead, a new group means a new bar
    /// means another install.
    static DONE: RefCell<Vec<(isize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// Drops a closed window's record. Window numbers are not reused within a session, so this
/// is housekeeping rather than correctness — but a long session that opens and closes tabs
/// all day would otherwise grow this list forever.
pub(crate) fn forget(window_number: isize) {
    DONE.with_borrow_mut(|done| done.retain(|(number, _)| *number != window_number));
}

/// Whether `view`'s class is exactly `class`.
///
/// Compares the runtime's own NUL-terminated name in place. The obvious spelling —
/// `name().to_string_lossy().into_owned() == "NSTabBar"` — allocates a `String` per view
/// visited, and `install` walks about twenty-five views on every one of the model pump's
/// twenty ticks a second. This version allocates nothing at all.
fn class_is(view: &NSView, class: &CStr) -> bool {
    let object: &AnyObject = view.as_ref();
    object.class().name() == class
}

/// The first view under `root` of class `class`, depth first.
fn descendant(root: &NSView, class: &CStr) -> Option<Retained<NSView>> {
    if class_is(root, class) {
        return Some(root.retain());
    }
    root.subviews()
        .iter()
        .find_map(|sub| descendant(&sub, class))
}

/// The tab bar, which lives in the titlebar of the group's *selected* window and nowhere
/// else — walking any other window of the group finds an ordinary titlebar and nothing.
fn tab_bar(window: &NSWindow) -> Option<Retained<NSView>> {
    let content = window.contentView()?;
    let frame_view = unsafe { content.superview() }?;
    descendant(&frame_view, TAB_BAR)
}

/// A right-click at the centre of `view`, in the window coordinates `menuForEvent:` wants.
///
/// Synthetic, and never posted anywhere: it exists only to ask a view for the menu it would
/// put up. The probe called this repeatedly with no effect on tab selection or order.
fn right_click(view: &NSView, window: &NSWindow) -> Option<Retained<NSEvent>> {
    let bounds = view.bounds();
    let centre = NSPoint::new(bounds.size.width * 0.5, bounds.size.height * 0.5);
    let in_window = view.convertPoint_toView(centre, None);
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::RightMouseDown,
        in_window,
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        0.0,
    )
}

/// The window that hosts the tab bar for whatever group `window` is in.
fn tab_bar_host(window: &NSWindow) -> Option<Retained<NSWindow>> {
    window.tabGroup()?.selectedWindow()
}

/// Adds `Rename Tab…` to the tab context menu, unless it is already there.
///
/// Called from the 20 Hz model pump, because there is no bar to find until a run loop turn
/// *after* the group forms — a window made key in the same turn it is tabbed finds nothing,
/// and a one-shot install on that edge would never look again (measured: the first version
/// of this shipped that bug, and `tests/tab_title.rs` caught it).
///
/// The cost, per pump: a window on its own stops at `tabGroup()` — one Objective-C call, no
/// allocation. A tabbed window walks about twenty-five titlebar views comparing class names
/// in place (`class_is` allocates nothing) and then compares one pointer. Only a bar this
/// window has not been installed into yet goes on to ask AppKit for the menu.
pub(crate) fn install(window: &NSWindow) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // Not `is_some()`: a window on its own is still in a group of one, and a group of one
    // has no tab bar to hold a menu.
    if window
        .tabGroup()
        .is_none_or(|group| group.windows().len() < 2)
    {
        return;
    }
    let Some(host) = tab_bar_host(window) else {
        return;
    };
    let Some(bar) = tab_bar(&host) else { return };
    let number = window.windowNumber();
    let bar_ptr = Retained::as_ptr(&bar) as usize;
    if DONE.with_borrow(|done| done.contains(&(number, bar_ptr))) {
        return;
    }
    let Some(event) = right_click(&bar, &host) else {
        return;
    };
    let Some(menu) = bar.menuForEvent(&event) else {
        return;
    };
    let title = NSString::from_str(RENAME_TITLE);
    // Recorded before the presence check, not after: another window of this group having
    // already installed into the shared menu is a success for this one too, and rediscovering
    // that by asking AppKit for the menu on every pump is exactly what the record avoids.
    DONE.with_borrow_mut(|done| {
        done.retain(|(other, _)| *other != number);
        done.push((number, bar_ptr));
    });
    if menu.indexOfItemWithTitle(&title) >= 0 {
        return;
    }
    // Appended after a separator rather than inserted at the top: AppKit's four items keep
    // the positions a user's hand already knows, and `Close Tab` in particular does not
    // move under a pointer aimed at it.
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &title,
            Some(sel!(renameTab:)),
            &NSString::from_str(""),
        )
    };
    // No target set here on purpose. AppKit overwrites it with the clicked tab's window
    // every time the menu opens, and that window is a `TerminalWindow`, which answers
    // `renameTab:` — see the module note. Setting one of our own only made the item grey.
    menu.addItem(&item);
}

/// The tab context menu's item titles, in order.
///
/// Public for `tests/tab_title.rs`, which has no other way to read it: the menu belongs to a
/// private view that no accessor reaches, and a unit test cannot build a tab group at all.
/// Empty when this window is not in a group, or the bar has not been built yet.
pub fn context_menu_titles(window: &NSWindow) -> Vec<String> {
    let Some(host) = tab_bar_host(window) else {
        return Vec::new();
    };
    let Some(bar) = tab_bar(&host) else {
        return Vec::new();
    };
    let Some(event) = right_click(&bar, &host) else {
        return Vec::new();
    };
    let Some(menu) = bar.menuForEvent(&event) else {
        return Vec::new();
    };
    menu.itemArray()
        .iter()
        .map(|item| item.title().to_string())
        .collect()
}

/// Whether AppKit validates the items of the tab menu when it opens.
///
/// Public for `tests/tab_title.rs`. Automatic enabling is what greyed the item out in the
/// first place — it asks the target whether it answers the action — so this is the switch
/// that makes `rename_item_state` below mean anything.
pub fn context_menu_validates(window: &NSWindow) -> bool {
    let Some(host) = tab_bar_host(window) else {
        return false;
    };
    let Some(bar) = tab_bar(&host) else {
        return false;
    };
    let Some(event) = right_click(&bar, &host) else {
        return false;
    };
    bar.menuForEvent(&event)
        .is_some_and(|menu| menu.autoenablesItems())
}

/// What AppKit's own validation makes of the item: `(has target, target answers the action,
/// enabled after `update`)`. `None` when the item is not on the menu.
///
/// Public for `tests/tab_title.rs`. An item that is installed but **grey** is the failure the
/// owner hit first, and it is invisible to every other reading here — the title is on the
/// menu either way.
pub fn rename_item_state(window: &NSWindow) -> Option<(bool, bool, bool)> {
    let host = tab_bar_host(window)?;
    let bar = tab_bar(&host)?;
    let event = right_click(&bar, &host)?;
    let menu = bar.menuForEvent(&event)?;
    let index = menu.indexOfItemWithTitle(&NSString::from_str(RENAME_TITLE));
    if index < 0 {
        return None;
    }
    let item = menu.itemAtIndex(index)?;
    let target: *mut AnyObject = unsafe { msg_send![&*item, target] };
    let answers =
        !target.is_null() && unsafe { msg_send![&*target, respondsToSelector: sel!(renameTab:)] };
    menu.update();
    Some((!target.is_null(), answers, item.isEnabled()))
}

/// Asks for a name, starting from what the tab reads now.
///
/// An `NSAlert`, which is what `app::fatal` already uses and what Ghostty puts up for the
/// same command. The app's own surfaces are drawn by the Kit and stay that way; this is a
/// one-shot system prompt, not a piece of the terminal's chrome.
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
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(260.0, 24.0)),
    );
    field.setStringValue(&NSString::from_str(current));
    field.setSelectable(true);
    alert.setAccessoryView(Some(&field));
    // Without this the field is not first responder and the first keystroke is swallowed by
    // the alert's default button instead of typed.
    alert.window().setInitialFirstResponder(Some(&field));

    (alert.runModal() == NSAlertFirstButtonReturn).then(|| field.stringValue().to_string())
}

/// Puts `name` on `window`'s tab, or gives the tab back to the folder when it is blank.
///
/// Split out of the action so the trim and the clear can be tested: everything around it is
/// a modal dialog, which a test cannot answer.
pub fn apply_rename(window: &NSWindow, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        // Back under the window title, which `sync_window_title` is still keeping current.
        window.tab().setTitle(None);
    } else {
        window.tab().setTitle(Some(&NSString::from_str(name)));
    }
}

/// The `Rename Tab…` item's action, as `TerminalWindow` receives it.
///
/// `window` is the tab that was right-clicked, because AppKit retargeted the item to it —
/// no pointer arithmetic, no guessing, and correct for a tab that is not the selected one.
pub(crate) fn rename_window(mtm: MainThreadMarker, window: &NSWindow) {
    let Some(name) = ask_for_name(mtm, &window.tab().title().to_string()) else {
        return;
    };
    apply_rename(window, &name);
}

#[cfg(test)]
mod tests {
    use super::RENAME_TITLE;

    /// The ellipsis is one character, not three periods: macOS menu items that open a
    /// dialog end in `…`, and three dots is the tell of an item typed by hand.
    #[test]
    fn the_item_promises_a_dialog_with_a_real_ellipsis() {
        assert!(RENAME_TITLE.ends_with('…'));
        assert!(!RENAME_TITLE.ends_with("..."));
    }
}
