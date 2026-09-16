//! Actions shared by the custom tab header and the terminal window subclass.
//!
//! The previous native-strip integration walked AppKit's private `NSTabBar` hierarchy
//! from every 20 Hz model pump to append `Rename Tab…`. The window-owned custom header
//! builds its own short-lived context menu for the exact clicked tab, so no private class
//! lookup, polling cache, or persistent menu object remains.

use objc2::{MainThreadOnly, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSMenu, NSMenuItem, NSTextField, NSWindow,
    NSWindowStyleMask,
};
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

/// Move Tab submenu rows carry the destination window number as tag. Tags identify
/// windows because menu items outlive any borrowed window reference while tracked.
pub(crate) const MOVE_TAB_TITLE: &str = "Move Tab to Window…";

/// Names one live terminal window for the Move Tab submenu.
pub(crate) struct MoveTarget {
    pub(crate) number: isize,
    pub(crate) title: String,
}

/// Whether the Window-menu command can produce a picker now. This shares the same source,
/// sheet and live-window checks as picker construction without allocating titles or a target
/// list during AppKit validation.
pub(crate) fn has_move_tab_destination(mtm: MainThreadMarker, source: &NSWindow) -> bool {
    if crate::close::confirmation_pending() || source.attachedSheet().is_some() {
        return false;
    }
    let Some(id) = crate::window_background::selected_tab_id(source) else {
        return false;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.orderedWindows()
        .iter()
        .any(|window| is_move_target(source, id, &window))
        || crate::app::terminal_windows_newest_first()
            .into_iter()
            .any(|window| is_move_target(source, id, &window))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn has_move_tab_destination_for_probe(mtm: MainThreadMarker, source: &NSWindow) -> bool {
    has_move_tab_destination(mtm, source)
}

/// Lists every compatible destination window for the selected tab: live terminal windows
/// except the source itself, with neither side underneath a sheet, newest-first by z-order
/// with a stable fallback.
pub(crate) fn move_targets(mtm: MainThreadMarker, source: &NSWindow) -> Vec<MoveTarget> {
    if crate::close::confirmation_pending() || source.attachedSheet().is_some() {
        return Vec::new();
    }
    let Some(id) = crate::window_background::selected_tab_id(source) else {
        return Vec::new();
    };
    let app = NSApplication::sharedApplication(mtm);
    let mut numbers = Vec::new();
    let mut titles = Vec::new();
    let mut add = |window: &NSWindow| {
        let number = window.windowNumber();
        if !numbers.contains(&number) && is_move_target(source, id, window) {
            numbers.push(number);
            titles.push(window.title().to_string());
        }
    };
    for window in app.orderedWindows().iter() {
        add(&window);
    }
    for window in crate::app::terminal_windows_newest_first() {
        add(&window);
    }
    numbers
        .into_iter()
        .zip(disambiguated_window_titles(&titles))
        .map(|(number, title)| MoveTarget { number, title })
        .collect()
}

/// Names destinations by what the user sees on them. Equal titles (every idle shell is
/// "zsh") get an ordinal in menu order; a WindowServer number means nothing to a person.
pub(crate) fn disambiguated_window_titles(titles: &[String]) -> Vec<String> {
    let base: Vec<&str> = titles
        .iter()
        .map(|title| match title.trim() {
            "" => "Terminal Window",
            title => title,
        })
        .collect();
    base.iter()
        .enumerate()
        .map(|(index, title)| {
            if base.iter().filter(|other| *other == title).count() == 1 {
                return (*title).to_owned();
            }
            let ordinal = base[..=index]
                .iter()
                .filter(|other| *other == title)
                .count();
            format!("{title} ({ordinal})")
        })
        .collect()
}

fn is_move_target(source: &NSWindow, id: crate::tab_model::TabId, window: &NSWindow) -> bool {
    !std::ptr::eq(source, window)
        && window.attachedSheet().is_none()
        && is_live_terminal_window(window)
        && crate::window_background::can_transfer_tab(source, id, window)
}

fn is_live_terminal_window(window: &NSWindow) -> bool {
    crate::app::live_terminal_window(window)
        && window.styleMask().contains(NSWindowStyleMask::Closable)
        && crate::window_background::tab_count(window) > 0
}

/// Stores the captured source identity on a short-lived move-menu row. The destination
/// keeps using the ordinary NSInteger tag; representedObject is reserved for the stable
/// TabId so a selection change while AppKit tracks the menu cannot retarget the action.
pub(crate) fn set_move_menu_tab_id(item: &NSMenuItem, id: crate::tab_model::TabId) {
    let represented = NSString::from_str(&id.raw().to_string());
    unsafe { item.setRepresentedObject(Some(&represented)) };
}

fn move_menu_tab_id(item: &NSMenuItem) -> Option<crate::tab_model::TabId> {
    let represented = item.representedObject()?.downcast::<NSString>().ok()?;
    crate::tab_model::TabId::from_raw(represented.to_string().parse().ok()?)
}

/// Moves the exact tab captured when the menu was built into the destination named by
/// the item's tag. Stale source IDs/windows and failed transfers are all harmless no-ops.
pub(crate) fn move_menu_tab_to_window(source: &NSWindow, item: &NSMenuItem) -> bool {
    let Some(id) = move_menu_tab_id(item) else {
        return false;
    };
    move_tab_id_to_window_number(source, id, item.tag())
}

fn move_tab_id_to_window_number(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    number: isize,
) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(destination) = NSApplication::sharedApplication(mtm)
        .orderedWindows()
        .iter()
        .find(|window| window.windowNumber() == number)
        .or_else(|| {
            crate::app::terminal_windows_newest_first()
                .into_iter()
                .find(|window| window.windowNumber() == number)
        })
    else {
        return false;
    };
    move_tab_to_window(source, id, &destination)
}

/// Opens a native destination picker for the selected tab. This is the keyboard and
/// Full Keyboard Access path when the source has a hidden single-tab strip. Menu rows
/// carry an ephemeral window number and resolve it again when selected, so a target that
/// closes while the menu is tracking becomes a harmless no-op.
pub(crate) fn show_move_tab_menu(mtm: MainThreadMarker, source: &NSWindow) -> bool {
    let targets = move_targets(mtm, source);
    let Some(id) = crate::window_background::selected_tab_id(source) else {
        return false;
    };
    let Some(content) = source.contentView() else {
        return false;
    };
    if targets.is_empty() {
        return false;
    }
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(MOVE_TAB_TITLE));
    for target in targets {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(&target.title),
                Some(sel!(moveSelectedTabToWindow:)),
                &NSString::from_str(""),
            )
        };
        item.setTag(target.number);
        set_move_menu_tab_id(&item, id);
        unsafe { item.setTarget(Some(source)) };
        menu.addItem(&item);
    }
    menu.update();
    let bounds = content.bounds();
    let anchor = NSPoint::new(
        (bounds.size.width - menu.size().width - 12.0).max(12.0),
        (bounds.size.height - 45.0).max(0.0),
    );
    menu.popUpMenuPositioningItem_atLocation_inView(None, anchor, Some(&content))
}

/// Shared pointer/menu transfer entry: clamps to a valid slot and refuses no-op or
/// stale moves. The last tab of the destination controller is the default slot, so a
/// menu move appends without needing a drop coordinate.
pub(crate) fn move_tab_to_window(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
) -> bool {
    if std::ptr::eq(source, destination) {
        return false;
    }
    let insertion = crate::window_background::tab_count(destination);
    crate::window_background::transfer_tab(source, id, destination, insertion)
}

#[cfg(test)]
mod tests {
    use super::{MOVE_TAB_TITLE, RENAME_TITLE};

    #[test]
    fn the_item_promises_a_dialog_with_a_real_ellipsis() {
        assert!(RENAME_TITLE.ends_with('…'));
        assert!(!RENAME_TITLE.ends_with("..."));
    }

    #[test]
    fn move_targets_name_windows_distinctly() {
        assert!(!MOVE_TAB_TITLE.is_empty());
        assert!(MOVE_TAB_TITLE.contains("Window") || MOVE_TAB_TITLE.contains("Move"));
    }

    #[test]
    fn equal_window_titles_are_numbered_without_window_server_ids() {
        let titles = ["zsh", "build", "zsh", "", "zsh", ""].map(String::from);
        assert_eq!(
            super::disambiguated_window_titles(&titles),
            [
                "zsh (1)",
                "build",
                "zsh (2)",
                "Terminal Window (1)",
                "zsh (3)",
                "Terminal Window (2)",
            ]
        );
        assert_eq!(
            super::disambiguated_window_titles(&["only".to_owned()]),
            ["only"]
        );
    }
}
