//! The application menu.
//!
//! There was none: every chord lived in `TerminalView::keyDown:`, which is unreachable the
//! moment a window that is not a terminal becomes key. The settings window is that window,
//! so `⌘,`, `⌘W` and `⌘Q` move here.
//!
//! The items are a table rather than a sequence of `addItem:` calls, so the chords can be
//! checked without a main thread and a running `NSApplication`.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSString};

define_class!(
    // SAFETY: NSObject imposes no subclassing requirements, and this type has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTMenuTarget"]
    struct MenuTarget;

    impl MenuTarget {
        /// `⌘,` and the Settings… item.
        ///
        /// Targeted explicitly rather than left to the responder chain: with every window
        /// closed the chain reaches nobody, and the item would grey out exactly when the
        /// user most needs it. Settings belong to the application, so they must open with
        /// no terminal on screen.
        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            if let Some(mtm) = MainThreadMarker::new() {
                crate::settings_window::open_or_focus(mtm);
            }
        }
    }
);

thread_local! {
    static TARGET: RefCell<Option<Retained<MenuTarget>>> = const { RefCell::new(None) };
}

fn menu_target(mtm: MainThreadMarker) -> Retained<MenuTarget> {
    TARGET.with_borrow_mut(|slot| {
        slot.get_or_insert_with(|| unsafe { msg_send![MenuTarget::alloc(mtm), init] })
            .clone()
    })
}

pub struct Item {
    pub title: &'static str,
    /// Empty for a separator.
    pub selector: &'static str,
    pub key: &'static str,
    pub shift: bool,
}

const SEPARATOR: Item = Item {
    title: "",
    selector: "",
    key: "",
    shift: false,
};

pub const APP: &[Item] = &[
    Item {
        title: "About Metalterm",
        selector: "orderFrontStandardAboutPanel:",
        key: "",
        shift: false,
    },
    SEPARATOR,
    Item {
        title: "Settings…",
        selector: "openSettings:",
        key: ",",
        shift: false,
    },
    SEPARATOR,
    Item {
        title: "Hide Metalterm",
        selector: "hide:",
        key: "h",
        shift: false,
    },
    Item {
        title: "Hide Others",
        selector: "hideOtherApplications:",
        key: "h",
        shift: true,
    },
    SEPARATOR,
    Item {
        title: "Quit Metalterm",
        selector: "terminate:",
        key: "q",
        shift: false,
    },
];

pub const EDIT: &[Item] = &[
    Item {
        title: "Copy",
        selector: "copy:",
        key: "c",
        shift: false,
    },
    Item {
        title: "Paste",
        selector: "paste:",
        key: "v",
        shift: false,
    },
];

pub const WINDOW: &[Item] = &[
    Item {
        title: "Minimize",
        selector: "performMiniaturize:",
        key: "m",
        shift: false,
    },
    Item {
        title: "Close",
        selector: "performClose:",
        key: "w",
        shift: false,
    },
];

fn selector_of(name: &str) -> Option<Sel> {
    Some(match name {
        "orderFrontStandardAboutPanel:" => sel!(orderFrontStandardAboutPanel:),
        "openSettings:" => sel!(openSettings:),
        "hide:" => sel!(hide:),
        "hideOtherApplications:" => sel!(hideOtherApplications:),
        "terminate:" => sel!(terminate:),
        "copy:" => sel!(copy:),
        "paste:" => sel!(paste:),
        "performMiniaturize:" => sel!(performMiniaturize:),
        "performClose:" => sel!(performClose:),
        _ => return None,
    })
}

fn submenu(mtm: MainThreadMarker, title: &str, items: &[Item]) -> Retained<NSMenuItem> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for item in items {
        if item.selector.is_empty() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        }
        let Some(selector) = selector_of(item.selector) else {
            continue;
        };
        let entry = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(item.title),
                Some(selector),
                &NSString::from_str(item.key),
            )
        };
        if item.shift {
            entry.setKeyEquivalentModifierMask(
                NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
            );
        }
        if item.selector == "openSettings:" {
            // The only item with an explicit target. Everything else belongs to the
            // responder chain, which is right for `copy:`, `performClose:` and friends.
            unsafe { entry.setTarget(Some(&menu_target(mtm))) };
        }
        menu.addItem(&entry);
    }
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&menu));
    holder
}

/// Builds the menu bar. Must run before the first window is on screen, so the chords are
/// live from the first keystroke.
pub fn install(mtm: MainThreadMarker, app: &NSApplication) {
    let bar = NSMenu::new(mtm);
    bar.addItem(&submenu(mtm, "Metalterm", APP));
    bar.addItem(&submenu(mtm, "Edit", EDIT));
    let window_item = submenu(mtm, "Window", WINDOW);
    bar.addItem(&window_item);
    app.setMainMenu(Some(&bar));
    if let Some(menu) = window_item.submenu() {
        // Lets AppKit add the tab commands and the window list to the menu it manages.
        app.setWindowsMenu(Some(&menu));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two chords the settings window depends on. Without them it is a window the user
    /// can open and then neither reopen nor close from the keyboard.
    #[test]
    fn the_menu_binds_the_chords_the_settings_window_needs() {
        let settings = APP
            .iter()
            .find(|item| item.selector == "openSettings:")
            .expect("no Settings item");
        assert_eq!(settings.key, ",");
        assert!(!settings.shift, "⌘, takes no shift");

        let close = WINDOW
            .iter()
            .find(|item| item.selector == "performClose:")
            .expect("no Close item");
        assert_eq!(close.key, "w");

        let quit = APP
            .iter()
            .find(|item| item.selector == "terminate:")
            .expect("no Quit item");
        assert_eq!(quit.key, "q");
    }

    /// A key equivalent is one character. AppKit ignores a longer one silently, which would
    /// make the chord quietly dead rather than loudly wrong.
    #[test]
    fn every_key_equivalent_is_one_character() {
        for item in APP.iter().chain(EDIT).chain(WINDOW) {
            assert!(
                item.key.is_empty() || item.key.chars().count() == 1,
                "`{}` has a {}-character key equivalent",
                item.title,
                item.key.chars().count()
            );
        }
    }

    /// Every name in the table resolves. A typo would silently drop the item from the menu.
    #[test]
    fn every_selector_name_resolves() {
        for item in APP.iter().chain(EDIT).chain(WINDOW) {
            if item.selector.is_empty() {
                continue;
            }
            assert!(
                selector_of(item.selector).is_some(),
                "`{}` names an unknown selector `{}`",
                item.title,
                item.selector
            );
        }
    }
}
