//! The application menu.
//!
//! There was none: every chord lived in `TerminalView::keyDown:`, which is unreachable the
//! moment a window that is not a terminal becomes key. The settings window is that window,
//! so `⌘,`, `⌘W` and `⌘Q` move here. `⌘N` and `⌘T` (New Window, New Tab) had the same
//! problem and never moved with the others — with Settings key there was no menu entry and
//! no reachable chord for either, so this is where they land too.
//!
//! The items are a table rather than a sequence of `addItem:` calls, so the chords can be
//! checked without a main thread and a running `NSApplication`.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, Sel};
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

        /// `⌘N` and New Window. Same reason as `openSettings:`: the responder chain is
        /// exactly what goes missing the moment a non-terminal window (Settings) is key,
        /// which is the one state this item most needs to survive.
        #[unsafe(method(newWindow:))]
        fn new_window(&self, _sender: Option<&AnyObject>) {
            if let Some(mtm) = MainThreadMarker::new() {
                crate::app::open_window(mtm);
            }
        }

        /// `⌘T` and New Tab. Also targeted explicitly: the responder-chain copy in
        /// `TerminalView::keyDown:` starts from `self.window()`, which a menu invocation
        /// has no equivalent of, so this goes through `app::open_tab_in_frontmost` instead.
        #[unsafe(method(newTab:))]
        fn new_tab(&self, _sender: Option<&AnyObject>) {
            if let Some(mtm) = MainThreadMarker::new() {
                crate::app::open_tab_in_frontmost(mtm);
            }
        }

        /// Greys out New Tab when there is no terminal window left for a tab to join.
        /// Every other item this target owns is unconditional.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> Bool {
            let enabled = if item.action() == Some(sel!(newTab:)) {
                crate::app::has_terminal_window()
            } else {
                true
            };
            Bool::new(enabled)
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

/// New Window and New Tab. A File menu is where every other macOS terminal (Terminal.app,
/// iTerm2) puts these, and this app has none yet — inventing a home for them in Edit or
/// Window would be less idiomatic than the one menu Cocoa apps already expect this pair
/// to live in, not more.
pub const FILE: &[Item] = &[
    Item {
        title: "New Window",
        selector: "newWindow:",
        key: "n",
        shift: false,
    },
    Item {
        title: "New Tab",
        selector: "newTab:",
        key: "t",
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
        "newWindow:" => sel!(newWindow:),
        "newTab:" => sel!(newTab:),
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
        if matches!(item.selector, "openSettings:" | "newWindow:" | "newTab:") {
            // The only items with an explicit target. Everything else belongs to the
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
    bar.addItem(&submenu(mtm, "File", FILE));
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
        for item in APP.iter().chain(FILE).chain(EDIT).chain(WINDOW) {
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
        for item in APP.iter().chain(FILE).chain(EDIT).chain(WINDOW) {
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

    /// New Window and New Tab: the gap this menu's header comment describes. Both chords
    /// used to live only in `TerminalView::keyDown:`, unreachable once a non-terminal
    /// window (Settings) is key — the same reason `⌘,`, `⌘W` and `⌘Q` had to move here.
    #[test]
    fn the_menu_binds_new_window_and_new_tab() {
        let new_window = FILE
            .iter()
            .find(|item| item.selector == "newWindow:")
            .expect("no New Window item");
        assert_eq!(new_window.key, "n");
        assert!(!new_window.shift, "⌘N takes no shift");

        let new_tab = FILE
            .iter()
            .find(|item| item.selector == "newTab:")
            .expect("no New Tab item");
        assert_eq!(new_tab.key, "t");
        assert!(!new_tab.shift, "⌘T takes no shift");
    }
}
