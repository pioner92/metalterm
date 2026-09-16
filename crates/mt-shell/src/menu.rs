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
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, Sel};
use objc2::{MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSResponder, NSWorkspace,
};
use objc2_foundation::{MainThreadMarker, NSString, NSURL};

use crate::keys;
use crate::view::{guard, guard_with};

/// Resolves application-owned validation rules without constructing AppKit UI.
///
/// The closures are deliberately lazy. Validating an unrelated item must not load Sparkle,
/// and validating Check for Updates must not inspect terminal windows. Besides avoiding work
/// on every menu opening, this gives the routing contract a deterministic test seam.
fn application_action_enabled(
    action: Option<Sel>,
    can_open_tab: impl FnOnce() -> bool,
    has_terminal_window: impl FnOnce() -> bool,
    updater_can_check: impl FnOnce() -> bool,
    modal_actions_available: impl FnOnce() -> bool,
) -> bool {
    match action {
        Some(action) if action == sel!(newWindow:) => modal_actions_available(),
        Some(action) if action == sel!(newTab:) => modal_actions_available() && can_open_tab(),
        Some(action) if action == sel!(closeAllWindows:) => {
            modal_actions_available() && has_terminal_window()
        }
        Some(action) if action == sel!(checkForUpdates:) => updater_can_check(),
        _ => true,
    }
}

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
            // Returns `()`, so the fallback is "the menu item did nothing" — a dead click,
            // which is what the user already gets when a panic aborts, minus the abort (#59).
            guard("openSettings:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::settings_window::open_or_focus(mtm);
                }
            });
        }

        /// Check for Updates…. Targeted explicitly for the same reason as `openSettings:`,
        /// and one of its own: an update is about the application, so the item has to work
        /// with no terminal window on screen at all — which is exactly the state someone is
        /// in when they have just launched a build they suspect is old.
        #[unsafe(method(checkForUpdates:))]
        fn check_for_updates(&self, _sender: Option<&AnyObject>) {
            // Returns `()`, so the fallback is "the menu item did nothing" — a dead click,
            // which is what the user already gets when a panic aborts, minus the abort (#59).
            guard("checkForUpdates:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::updater::check_for_updates(mtm);
                }
            });
        }

        /// Opens Metalterm's GitHub issue tracker in the user's default browser.
        #[unsafe(method(reportIssue:))]
        fn report_issue(&self, _sender: Option<&AnyObject>) {
            guard("reportIssue:", || {
                open_web_url("https://github.com/pioner92/metalterm-site/issues");
            });
        }

        /// Opens the published release notes in the user's default browser.
        #[unsafe(method(viewReleaseNotes:))]
        fn view_release_notes(&self, _sender: Option<&AnyObject>) {
            guard("viewReleaseNotes:", || {
                open_web_url("https://github.com/pioner92/metalterm-site/releases");
            });
        }

        /// `⌘N` and New Window. Same reason as `openSettings:`: the responder chain is
        /// exactly what goes missing the moment a non-terminal window (Settings) is key,
        /// which is the one state this item most needs to survive.
        #[unsafe(method(newWindow:))]
        fn new_window(&self, _sender: Option<&AnyObject>) {
            // Returns `()`, so the fallback is "the menu item did nothing" — a dead click,
            // which is what the user already gets when a panic aborts, minus the abort (#59).
            guard("newWindow:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::app::open_window(mtm);
                }
            });
        }

        /// `⌘T` and New Tab. Also targeted explicitly: the responder-chain copy in
        /// `TerminalView::keyDown:` starts from `self.window()`, which an ordinary menu
        /// invocation has no equivalent of, so this resolves an originating terminal when
        /// available and otherwise uses the frontmost terminal window.
        #[unsafe(method(newTab:))]
        fn new_tab(&self, sender: Option<&AnyObject>) {
            // Returns `()`, so the fallback is "the menu item did nothing" — a dead click,
            // which is what the user already gets when a panic aborts, minus the abort (#59).
            guard("newTab:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::app::open_tab_from_sender_or_frontmost(sender, mtm);
                }
            });
        }

        /// `⌥⇧⌘W` and Close All Windows. Targeted rather than left to the chain for the
        /// reason above and one more: it is about every window, not about the one the
        /// keyboard happens to be in.
        #[unsafe(method(closeAllWindows:))]
        fn close_all_windows(&self, _sender: Option<&AnyObject>) {
            // Returns `()`, so the fallback is "the menu item did nothing" — a dead click,
            // which is what the user already gets when a panic aborts, minus the abort (#59).
            guard("closeAllWindows:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::app::close_all_windows(mtm);
                }
            });
        }

        /// Greys out New Tab unless the same capacity/sheet preflight its action uses will
        /// admit a tab, Close All Windows when there is nothing to close, and Check for
        /// Updates… when this build has no updater behind it or Sparkle is already busy.
        /// Every other item this target owns is unconditional.
        ///
        /// Check for Updates… is the one place where greying out beats leaving enabled: an
        /// unbundled run has no framework to load and a build with no feed has nowhere to
        /// look, so the click cannot do anything, ever — not "might fail this time".
        ///
        /// The responder chain validates the rest by itself: an item with no target whose
        /// action nothing on the chain answers is disabled by AppKit, which is exactly
        /// right for the splits, the maximize toggle and the two window closes while the
        /// settings window is key.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> Bool {
            // `Bool::YES`, not `Default` (#59). `Bool` is not `Default` anyway, and the
            // choice matters: greying an item out on a swallowed failure hides the only
            // way the user has to act, while leaving it enabled costs at most one click
            // that does nothing. This method only ever *disables* these three application
            // actions, so "enabled" is also the answer it gives for everything else.
            guard_with("validateMenuItem:", Bool::YES, || {
                let enabled = application_action_enabled(
                    item.action(),
                    crate::app::can_open_tab,
                    crate::app::has_terminal_window,
                    crate::updater::can_check_for_updates,
                    || !crate::close::confirmation_pending(),
                );
                Bool::new(enabled)
            })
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

/// Opens a web address with the browser the user has chosen as their default.
fn open_web_url(address: &str) {
    let address = NSString::from_str(address);
    let Some(url) = NSURL::URLWithString(&address) else {
        return;
    };
    NSWorkspace::sharedWorkspace().openURL(&url);
}

fn fallback_menu_character(
    key_code: u16,
    chars: &str,
    command: bool,
    layout_uses_ascii_letters: bool,
) -> Option<char> {
    if !command {
        return None;
    }
    let normalized = keys::shortcut_ascii_for_layout(key_code, chars, layout_uses_ascii_letters)?;
    let mut raw = chars.chars();
    if let (Some(character), None) = (raw.next(), raw.next())
        && character.to_ascii_lowercase() == normalized
    {
        return None;
    }
    Some(normalized)
}

fn key_equivalent_modifiers(flags: NSEventModifierFlags) -> NSEventModifierFlags {
    flags.intersection(
        NSEventModifierFlags::Command
            | NSEventModifierFlags::Shift
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Control,
    )
}

fn menu_item_for_key_equivalent(
    menu: &NSMenu,
    character: char,
    modifiers: NSEventModifierFlags,
) -> Option<Retained<NSMenuItem>> {
    // `update` performs the same automatic target validation AppKit performs before a
    // normal menu shortcut. In particular, it keeps New Tab disabled when the settings
    // window is the only window left instead of letting this fallback bypass validation.
    menu.update();
    for item in menu.itemArray().iter() {
        if let Some(submenu) = item.submenu()
            && let Some(found) = menu_item_for_key_equivalent(&submenu, character, modifiers)
        {
            return Some(found);
        }
        if item
            .keyEquivalent()
            .to_string()
            .eq_ignore_ascii_case(&character.to_string())
            && key_equivalent_modifiers(item.keyEquivalentModifierMask()) == modifiers
        {
            return Some(item.clone());
        }
    }
    None
}

/// Finds and validates the exact responder-chain target for an untargeted menu item.
///
/// `NSMenu::update` starts automatic validation at the application's key window. That is
/// normally right, but it is not the chain that received this event during activation
/// transitions (and an offscreen AppKit harness intentionally has no key window at all).
/// Resolve from `responder` instead, then apply AppKit's documented validation precedence
/// before dispatching anything.
enum ResponderTarget {
    Enabled(Retained<NSResponder>),
    Disabled,
    Absent,
}

fn validated_responder_target(
    responder: &NSResponder,
    action: Sel,
    item: &NSMenuItem,
) -> ResponderTarget {
    let mut candidate = Some(responder.retain());
    while let Some(target) = candidate {
        if target.respondsToSelector(action) {
            let enabled = unsafe {
                if target.respondsToSelector(sel!(validateMenuItem:)) {
                    let answer: Bool = msg_send![&*target, validateMenuItem: item];
                    answer.as_bool()
                } else if target.respondsToSelector(sel!(validateUserInterfaceItem:)) {
                    let answer: Bool = msg_send![&*target, validateUserInterfaceItem: item];
                    answer.as_bool()
                } else {
                    true
                }
            };
            return if enabled {
                ResponderTarget::Enabled(target)
            } else {
                ResponderTarget::Disabled
            };
        }
        candidate = unsafe { target.nextResponder() };
    }
    ResponderTarget::Absent
}

fn application_owns_untargeted_action(action: Sel) -> bool {
    action == sel!(hide:) || action == sel!(hideOtherApplications:) || action == sel!(terminate:)
}

/// Dispatches a menu key equivalent by its normalized keyboard identity when the active
/// layout did not produce the menu's ASCII key equivalent.
///
/// Synthesizing a second `NSEvent` is deliberately avoided. AppKit consults the physical
/// key and current input source again inside `NSMenu::performKeyEquivalent:`, so a copied
/// event whose `characters` say `n` but whose key code still produces Russian `т` does not
/// activate New Window. Looking up the real `NSMenuItem` retains its single source of truth
/// for modifiers, action, target and validation, then sends exactly that action.
///
/// Returning `true` even when no menu item matched is intentional: once normalization
/// changed the key, offering the original scalar to AppKit could make a different
/// punctuation item fire (Russian grave -> `]`).
pub(crate) fn perform_layout_independent_key_equivalent(
    event: &NSEvent,
    responder: &NSResponder,
    layout_uses_ascii_letters: bool,
) -> bool {
    let flags = event.modifierFlags();
    let chars = event
        .charactersIgnoringModifiers()
        .map(|value| value.to_string())
        .unwrap_or_default();
    let Some(character) = fallback_menu_character(
        event.keyCode(),
        &chars,
        flags.contains(NSEventModifierFlags::Command),
        layout_uses_ascii_letters,
    ) else {
        return false;
    };
    let Some(mtm) = MainThreadMarker::new() else {
        return true;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(menu) = app.mainMenu() else {
        return true;
    };
    let Some(item) =
        menu_item_for_key_equivalent(&menu, character, key_equivalent_modifiers(flags))
    else {
        return true;
    };
    let Some(action) = item.action() else {
        return true;
    };
    // SAFETY: `action` and its optional explicit target come from the built NSMenuItem.
    // Untargeted items are resolved and validated from the view that received the event,
    // preserving its exact pane/settings chain instead of depending on key-window state.
    unsafe {
        if let Some(target) = item.target() {
            if item.isEnabled() {
                app.sendAction_to_from(action, Some(&target), Some(&item));
            }
        } else {
            match validated_responder_target(responder, action, &item) {
                ResponderTarget::Enabled(target) => {
                    // Dispatch on the exact target we just validated. `NSApplication`'s
                    // nil/key-window resolution is deliberately out of this path; during
                    // activation it may name a different chain than the event receiver.
                    target.tryToPerform_with(action, Some(&item));
                }
                ResponderTarget::Disabled => {}
                ResponderTarget::Absent if application_owns_untargeted_action(action) => {
                    // NSWindow.nextResponder is nil: application-owned untargeted actions
                    // such as Hide and Quit are resolved only by NSApplication. Restricting
                    // this fallback to that closed set prevents a pane action from ever
                    // being retargeted to a different key window.
                    if let Some(target) = app.targetForAction_to_from(action, None, Some(&item)) {
                        let validates_menu: bool =
                            msg_send![&*target, respondsToSelector: sel!(validateMenuItem:)];
                        let validates_ui: bool = msg_send![
                            &*target,
                            respondsToSelector: sel!(validateUserInterfaceItem:)
                        ];
                        let enabled = if validates_menu {
                            let answer: Bool = msg_send![&*target, validateMenuItem: &*item];
                            answer.as_bool()
                        } else if validates_ui {
                            let answer: Bool =
                                msg_send![&*target, validateUserInterfaceItem: &*item];
                            answer.as_bool()
                        } else {
                            true
                        };
                        if enabled {
                            app.sendAction_to_from(action, Some(&target), Some(&item));
                        }
                    }
                }
                ResponderTarget::Absent => {}
            }
        }
    }
    true
}

pub struct Item {
    pub title: &'static str,
    /// Empty for a separator.
    pub selector: &'static str,
    pub key: &'static str,
    /// Modifiers besides ⌘, which every key equivalent in this menu carries.
    pub shift: bool,
    pub option: bool,
    /// ⌃. Only the two split-resize arrows and Equalize Splits carry it — Ghostty's
    /// pairing, kept because ⌃⌘ is the one modifier combination this app had spent on
    /// nothing at all.
    pub control: bool,
    /// A submenu's items. Empty for an ordinary item, and an item with children carries
    /// no selector of its own: `Select Split ▸` and `Resize Split ▸` are how Ghostty
    /// keeps the arrow families findable, and eight arrow chords flat in one menu is the
    /// version nobody finds.
    pub children: &'static [Item],
}

/// State that is cheap to know when a terminal context menu opens.
///
/// There is deliberately no retained menu behind this. A menu belongs to the pane that requested
/// it, and keeping one per pane would turn a discrete gesture into permanent heap
/// residency. The caller samples these two booleans and builds the short native menu without
/// retaining it as pane state; AppKit owns its normal one-shot tracking lifetime.
#[derive(Clone, Copy)]
pub(crate) struct TerminalContextState {
    pub can_copy: bool,
    pub can_paste: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextGate {
    Always,
    Copy,
    Paste,
}

impl ContextGate {
    #[inline]
    fn enabled(self, state: TerminalContextState) -> bool {
        match self {
            Self::Always => true,
            Self::Copy => state.can_copy,
            Self::Paste => state.can_paste,
        }
    }
}

#[derive(Clone, Copy)]
struct ContextItem {
    title: &'static str,
    selector: &'static str,
    gate: ContextGate,
}

const CONTEXT_SEPARATOR: ContextItem = ContextItem {
    title: "",
    selector: "",
    gate: ContextGate::Always,
};

/// Stable rows keep the menu from moving under the pointer as selection or clipboard state
/// changes. Unavailable Copy/Paste rows are disabled rather than removed.
const TERMINAL_CONTEXT: &[ContextItem] = &[
    ContextItem {
        title: "Copy",
        selector: "copy:",
        gate: ContextGate::Copy,
    },
    ContextItem {
        title: "Paste",
        selector: "paste:",
        gate: ContextGate::Paste,
    },
    CONTEXT_SEPARATOR,
    ContextItem {
        title: "Split Right",
        selector: "splitRight:",
        gate: ContextGate::Always,
    },
    ContextItem {
        title: "Split Left",
        selector: "splitLeft:",
        gate: ContextGate::Always,
    },
    ContextItem {
        title: "Split Down",
        selector: "splitDown:",
        gate: ContextGate::Always,
    },
    ContextItem {
        title: "Split Up",
        selector: "splitUp:",
        gate: ContextGate::Always,
    },
    CONTEXT_SEPARATOR,
    ContextItem {
        title: "Clear Buffer",
        selector: "clearBuffer:",
        gate: ContextGate::Always,
    },
];

const SEPARATOR: Item = Item {
    title: "",
    selector: "",
    key: "",
    shift: false,
    option: false,
    control: false,
    children: &[],
};

pub const APP: &[Item] = &[
    Item {
        title: "About Metalterm",
        selector: "orderFrontStandardAboutPanel:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Check for Updates…",
        selector: "checkForUpdates:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Settings…",
        selector: "openSettings:",
        key: ",",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Hide Metalterm",
        selector: "hide:",
        key: "h",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Hide Others",
        selector: "hideOtherApplications:",
        key: "h",
        shift: true,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Quit Metalterm",
        selector: "terminate:",
        key: "q",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
];

/// New Window, New Tab, and the four split directions. A File menu is where every other macOS terminal
/// (Terminal.app, iTerm2) puts the first pair, and this app has none yet — inventing a home
/// for them in Edit or Window would be less idiomatic than the one menu Cocoa apps already
/// expect them in, not more. Ghostty and Warp both list their splits here beside them.
///
/// `⌘D` and `⌘⇧D` are also claimed by `TerminalView::performKeyEquivalent:`, which reaches the pane
/// that has the keyboard directly. The items still carry their chords: a badge next to the
/// name is how anyone finds out it exists, which is the whole reason this section is here.
pub const FILE: &[Item] = &[
    Item {
        title: "New Window",
        selector: "newWindow:",
        key: "n",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "New Tab",
        selector: "newTab:",
        key: "t",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Split Right",
        selector: "splitRight:",
        key: "d",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    // No chord, in Ghostty or Warp either: the menu is where Split Left lives.
    Item {
        title: "Split Left",
        selector: "splitLeft:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Split Down",
        selector: "splitDown:",
        key: "d",
        shift: true,
        option: false,
        control: false,
        children: &[],
    },
    // No chord: the menu is the discoverable path to the opposite direction.
    Item {
        title: "Split Up",
        selector: "splitUp:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
];

pub const EDIT: &[Item] = &[
    Item {
        title: "Copy",
        selector: "copy:",
        key: "c",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Paste",
        selector: "paste:",
        key: "v",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Select All",
        selector: "selectAll:",
        key: "a",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Find",
        selector: "",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: FIND,
    },
];

/// `Edit ▸ Find ▸` — where Ghostty puts the three search chords, and where macOS puts
/// them in every application that has a find bar.
///
/// All three were live before `R9f-01` (`on_key` answers `⌘F`, `⌘G` and `⌘⇧G`) and none of
/// them appeared anywhere a user could read. The chords stay claimed in
/// `claims_pane_chord`, so these items are badges: AppKit offers a key equivalent to the
/// view tree before the menu, the focused pane takes it, and the item never fires from the
/// keyboard at all. It fires from a click, which is why the selectors have to exist.
const FIND: &[Item] = &[
    Item {
        title: "Find…",
        selector: "showFind:",
        key: "f",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Find Next",
        selector: "findNext:",
        key: "g",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Find Previous",
        selector: "findPrevious:",
        key: "g",
        shift: true,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Use Selection for Find",
        selector: "useSelectionForFind:",
        key: "e",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Jump to Selection",
        selector: "jumpToSelection:",
        key: "j",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
];

/// The View menu, which this app did not have.
///
/// Four chords lived in `view.rs` and were findable nowhere: the three font sizes — which
/// every browser and terminal binds and which nothing else in this app can reach — and the
/// command palette. Ghostty's own View menu carries exactly these.
///
/// The two size chords are badged `⌘+` and `⌘−`, which is what Ghostty's own View menu
/// shows and what a hand reaches for. Both work either way: `font_size_chord` matches
/// `charactersIgnoringModifiers`, so the physical `=` key reports `"="` whether or not
/// shift is held, and `⌘=` grows the font exactly as `⌘+` does. The badge names the one
/// people type.
pub const VIEW: &[Item] = &[
    Item {
        title: "Reset Font Size",
        selector: "resetFontSize:",
        key: "0",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Increase Font Size",
        selector: "increaseFontSize:",
        // `+`, not `=`. The claim in `claims_pane_chord` covers both — shifted and not —
        // so the item is a badge either way and this is the one worth showing.
        key: "+",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Decrease Font Size",
        selector: "decreaseFontSize:",
        key: "-",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Command Palette",
        selector: "toggleCommandPalette:",
        key: "p",
        shift: true,
        option: false,
        control: false,
        children: &[],
    },
];

/// Links to the public support and release history for Metalterm.
pub const HELP: &[Item] = &[
    Item {
        title: "Report an Issue…",
        selector: "reportIssue:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Release Notes",
        selector: "viewReleaseNotes:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
];

/// `Select Split ▸` — the pane the keyboard moves to, by direction.
///
/// The chords are live in `TerminalView::performKeyEquivalent:` already — `focus_direction`
/// has claimed them since the split work. What was missing is any way to find out they
/// exist, which is what a menu is for.
const SELECT_SPLIT: &[Item] = &[
    Item {
        title: "Left",
        selector: "selectSplitLeft:",
        // NSLeftArrowFunctionKey. AppKit takes the character, and for an arrow that
        // character is a private-use codepoint, not a key code.
        key: "\u{f702}",
        shift: false,
        option: true,
        control: false,
        children: &[],
    },
    Item {
        title: "Right",
        selector: "selectSplitRight:",
        // NSRightArrowFunctionKey.
        key: "\u{f703}",
        shift: false,
        option: true,
        control: false,
        children: &[],
    },
    Item {
        title: "Above",
        selector: "selectSplitAbove:",
        key: "\u{f700}",
        shift: false,
        option: true,
        control: false,
        children: &[],
    },
    Item {
        title: "Below",
        selector: "selectSplitBelow:",
        key: "\u{f701}",
        shift: false,
        option: true,
        control: false,
        children: &[],
    },
];

/// `Resize Split ▸` — where the divider goes, and the one chord that puts every divider
/// back on an even share.
///
/// The direction names the divider's motion. The focused pane chooses the innermost split
/// on that axis, so a mixed nested layout never moves a divider the chord did not name.
const RESIZE_SPLIT: &[Item] = &[
    Item {
        title: "Equalize Splits",
        selector: "equalizeSplits:",
        key: "=",
        shift: false,
        option: false,
        control: true,
        children: &[],
    },
    Item {
        title: "Move Divider Left",
        selector: "resizeSplitLeft:",
        key: "\u{f702}",
        shift: false,
        option: false,
        control: true,
        children: &[],
    },
    Item {
        title: "Move Divider Right",
        selector: "resizeSplitRight:",
        key: "\u{f703}",
        shift: false,
        option: false,
        control: true,
        children: &[],
    },
    Item {
        title: "Move Divider Up",
        selector: "resizeSplitUp:",
        key: "\u{f700}",
        shift: false,
        option: false,
        control: true,
        children: &[],
    },
    Item {
        title: "Move Divider Down",
        selector: "resizeSplitDown:",
        key: "\u{f701}",
        shift: false,
        option: false,
        control: true,
        children: &[],
    },
];

/// Minimize, the maximize toggle, and Ghostty's four ways to close.
///
/// The `⌘W` family is a family, so it is listed as one: `⌘W` closes the pane, and each
/// added modifier widens what goes with it. Every one of them can end several running
/// shells at once and none of them asks — both Ghostty and Warp confirm before closing a
/// surface with a live process, and this app has no such prompt.
///
/// Toggle Maximize Active Pane is here rather than in File because it arranges a window
/// that already exists, which is what everything else in this menu does; `⌘⇧↩` is Warp's
/// chord for it.
pub const WINDOW: &[Item] = &[
    Item {
        title: "Minimize",
        selector: "performMiniaturize:",
        key: "m",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Toggle Maximize Active Pane",
        selector: "toggleMaximizePane:",
        // Return. AppKit takes the character, not a key code.
        key: "\r",
        shift: true,
        option: false,
        control: false,
        children: &[],
    },
    // `⌘[` and `⌘]` have moved the keyboard between panes since the split work and were
    // findable nowhere. Ghostty lists them here by these names; the chords stay claimed
    // in `claims_pane_chord`, so the item is the badge and the view is still what runs.
    Item {
        title: "Select Previous Split",
        selector: "selectPreviousSplit:",
        key: "[",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Select Next Split",
        selector: "selectNextSplit:",
        key: "]",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Select Split",
        selector: "",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: SELECT_SPLIT,
    },
    Item {
        title: "Resize Split",
        selector: "",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: RESIZE_SPLIT,
    },
    Item {
        title: "Show All Tabs",
        selector: "showAllTabs:",
        key: "\\",
        shift: true,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Move Tab to Window…",
        selector: "moveTabToWindow:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Move Tab to New Window",
        selector: "moveTabToNewWindow:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Show Tab Bar",
        selector: "toggleTabBar:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    SEPARATOR,
    Item {
        title: "Close",
        selector: "performClose:",
        key: "w",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Close Tab",
        selector: "closeTab:",
        key: "w",
        shift: false,
        option: true,
        control: false,
        children: &[],
    },
    Item {
        title: "Close Other Tabs",
        selector: "performCloseOtherTabs:",
        key: "",
        shift: false,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Close Window",
        selector: "closeWindow:",
        key: "w",
        shift: true,
        option: false,
        control: false,
        children: &[],
    },
    Item {
        title: "Close All Windows",
        selector: "closeAllWindows:",
        key: "w",
        shift: true,
        option: true,
        control: false,
        children: &[],
    },
];

/// The one place a menu item's selector name becomes a `Sel`. `tests/e2e.rs` sweeps the
/// tables above through it rather than keeping a second copy of this mapping, so an item
/// added here is exercised by that suite without anyone remembering to add it there.
pub fn selector_of(name: &str) -> Option<Sel> {
    Some(match name {
        "orderFrontStandardAboutPanel:" => sel!(orderFrontStandardAboutPanel:),
        "checkForUpdates:" => sel!(checkForUpdates:),
        "openSettings:" => sel!(openSettings:),
        "reportIssue:" => sel!(reportIssue:),
        "viewReleaseNotes:" => sel!(viewReleaseNotes:),
        "newWindow:" => sel!(newWindow:),
        "newTab:" => sel!(newTab:),
        "splitRight:" => sel!(splitRight:),
        "splitLeft:" => sel!(splitLeft:),
        "splitDown:" => sel!(splitDown:),
        "splitUp:" => sel!(splitUp:),
        "hide:" => sel!(hide:),
        "hideOtherApplications:" => sel!(hideOtherApplications:),
        "terminate:" => sel!(terminate:),
        "copy:" => sel!(copy:),
        "paste:" => sel!(paste:),
        "clearBuffer:" => sel!(clearBuffer:),
        "selectAll:" => sel!(selectAll:),
        "performMiniaturize:" => sel!(performMiniaturize:),
        "toggleMaximizePane:" => sel!(toggleMaximizePane:),
        "performClose:" => sel!(performClose:),
        "closeTab:" => sel!(closeTab:),
        "performCloseOtherTabs:" => sel!(performCloseOtherTabs:),
        "closeWindow:" => sel!(closeWindow:),
        "closeAllWindows:" => sel!(closeAllWindows:),
        "selectPreviousSplit:" => sel!(selectPreviousSplit:),
        "selectNextSplit:" => sel!(selectNextSplit:),
        "selectSplitLeft:" => sel!(selectSplitLeft:),
        "selectSplitRight:" => sel!(selectSplitRight:),
        "selectSplitAbove:" => sel!(selectSplitAbove:),
        "selectSplitBelow:" => sel!(selectSplitBelow:),
        "resizeSplitLeft:" => sel!(resizeSplitLeft:),
        "resizeSplitRight:" => sel!(resizeSplitRight:),
        "resizeSplitUp:" => sel!(resizeSplitUp:),
        "resizeSplitDown:" => sel!(resizeSplitDown:),
        "equalizeSplits:" => sel!(equalizeSplits:),
        "showFind:" => sel!(showFind:),
        "findNext:" => sel!(findNext:),
        "findPrevious:" => sel!(findPrevious:),
        "useSelectionForFind:" => sel!(useSelectionForFind:),
        "jumpToSelection:" => sel!(jumpToSelection:),
        "resetFontSize:" => sel!(resetFontSize:),
        "increaseFontSize:" => sel!(increaseFontSize:),
        "decreaseFontSize:" => sel!(decreaseFontSize:),
        "toggleCommandPalette:" => sel!(toggleCommandPalette:),
        "showAllTabs:" => sel!(showAllTabs:),
        "moveTabToWindow:" => sel!(moveTabToWindow:),
        "moveTabToNewWindow:" => sel!(moveTabToNewWindow:),
        "toggleTabBar:" => sel!(toggleTabBar:),
        _ => return None,
    })
}

/// Builds the terminal surface's context menu for one tracking session.
///
/// Every item targets `pane` explicitly. A right-click does not necessarily make its pane first
/// responder, so relying on the responder chain would let Copy, Paste or Split act on a different
/// pane. Automatic validation is disabled because it only asks whether the target implements the
/// selector; it cannot know the sampled selection or clipboard state and would re-enable rows we
/// intentionally disabled.
pub(crate) fn terminal_context_menu(
    mtm: MainThreadMarker,
    pane: &crate::view::TerminalView,
    state: TerminalContextState,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Metalterm"));
    menu.setAutoenablesItems(false);
    let target: &AnyObject = pane.as_ref();
    for item in TERMINAL_CONTEXT {
        if item.selector.is_empty() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        }
        let selector = selector_of(item.selector).expect("context menu item has a selector");
        let entry = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(item.title),
                Some(selector),
                &NSString::from_str(""),
            )
        };
        entry.setEnabled(item.gate.enabled(state));
        // SAFETY: `pane` is the TerminalView currently serving `menuForEvent:` and implements
        // every selector in this table. NSMenuItem stores its target as a zeroing weak reference,
        // so retaining the one-shot menu cannot keep the pane alive or leave a dangling target.
        unsafe { entry.setTarget(Some(target)) };
        menu.addItem(&entry);
    }
    menu
}

/// Whether an item is aimed at [`MenuTarget`] instead of at the responder chain.
///
/// The chain is right for anything that acts on the window or pane the keyboard is in —
/// the splits, the maximize toggle, `copy:`, `performClose:`, Close Tab and Close Window —
/// and it also greys those out by itself the moment no terminal is in the chain, which is
/// what should happen while the settings window is key.
///
/// The seven here are the ones that must survive exactly that state: six because they
/// belong to the application rather than to any window — an update, issue report or release
/// history is about the app, not about whichever window is frontmost — and Close All Windows
/// because a chain with no terminal on it is precisely when "close everything" still means
/// something.
fn has_explicit_target(selector: &str) -> bool {
    matches!(
        selector,
        "openSettings:"
            | "newWindow:"
            | "newTab:"
            | "closeAllWindows:"
            | "checkForUpdates:"
            | "reportIssue:"
            | "viewReleaseNotes:"
    )
}

fn submenu(mtm: MainThreadMarker, title: &str, items: &[Item]) -> Retained<NSMenuItem> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for item in items {
        // Children first: a submenu holder carries no selector either, so the separator
        // test below would eat it.
        if !item.children.is_empty() {
            let holder = submenu(mtm, item.title, item.children);
            // `submenu` leaves the holder untitled — right in the menu bar, where AppKit
            // reads the submenu's own title, and wrong inside a menu, where this item is
            // the row the user reads.
            holder.setTitle(&NSString::from_str(item.title));
            menu.addItem(&holder);
            continue;
        }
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
        if item.shift || item.option || item.control {
            // ⌘ alone is AppKit's default, so the mask is only ever set to add to it.
            let mut mask = NSEventModifierFlags::Command;
            if item.shift {
                mask |= NSEventModifierFlags::Shift;
            }
            if item.option {
                mask |= NSEventModifierFlags::Option;
            }
            if item.control {
                mask |= NSEventModifierFlags::Control;
            }
            entry.setKeyEquivalentModifierMask(mask);
        }
        if has_explicit_target(item.selector) {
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
    bar.addItem(&submenu(mtm, "View", VIEW));
    let window_item = submenu(mtm, "Window", WINDOW);
    bar.addItem(&window_item);
    let help_item = submenu(mtm, "Help", HELP);
    bar.addItem(&help_item);
    app.setMainMenu(Some(&bar));
    if let Some(menu) = window_item.submenu() {
        // Lets AppKit add the tab commands and the window list to the menu it manages.
        app.setWindowsMenu(Some(&menu));
    }
    // AppKit otherwise chooses the visible menu titled "Help" for its Spotlight search
    // field. Point it at an uninstalled menu instead, keeping our Help menu a plain list
    // of support links.
    let spotlight_help_menu = NSMenu::new(mtm);
    app.setHelpMenu(Some(&spotlight_help_menu));
}

/// The short menu shown when the user right-clicks Metalterm in the Dock.
///
/// It intentionally reuses the File menu's selectors and explicit targets: the Dock has
/// no terminal responder chain, so `newWindow:` and `newTab:` must reach `MenuTarget` in
/// exactly the same way as their menu-bar counterparts. Dock items do not advertise key
/// equivalents; the shortcuts remain available through the File menu.
pub fn dock_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Metalterm"));
    for item in &FILE[..2] {
        let selector = selector_of(item.selector).expect("Dock menu item has a selector");
        let entry = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(item.title),
                Some(selector),
                &NSString::from_str(""),
            )
        };
        // The Dock is outside a window's responder chain. Both actions are application
        // actions, and their target also supplies New Tab's enabled/disabled state.
        unsafe { entry.setTarget(Some(&menu_target(mtm))) };
        menu.addItem(&entry);
    }
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_menu_validation_follows_only_sparkles_readiness() {
        assert!(application_action_enabled(
            Some(sel!(checkForUpdates:)),
            || panic!("update validation must not inspect tab capacity"),
            || panic!("update validation must not inspect terminal windows"),
            || true,
            || panic!("update validation must not inspect modal state"),
        ));
        assert!(!application_action_enabled(
            Some(sel!(checkForUpdates:)),
            || panic!("update validation must not inspect tab capacity"),
            || panic!("update validation must not inspect terminal windows"),
            || false,
            || panic!("update validation must not inspect modal state"),
        ));
    }

    #[test]
    fn new_tab_validation_uses_admission_without_touching_other_services() {
        assert!(application_action_enabled(
            Some(sel!(newTab:)),
            || true,
            || panic!("New Tab validation must not inspect another terminal predicate"),
            || panic!("New Tab validation must not initialize Sparkle"),
            || true,
        ));
        assert!(!application_action_enabled(
            Some(sel!(newTab:)),
            || false,
            || panic!("New Tab validation must not inspect another terminal predicate"),
            || panic!("New Tab validation must not initialize Sparkle"),
            || true,
        ));
    }

    #[test]
    fn close_all_validation_only_inspects_terminal_presence() {
        assert!(application_action_enabled(
            Some(sel!(closeAllWindows:)),
            || panic!("Close All validation must not inspect tab capacity"),
            || true,
            || panic!("Close All validation must not initialize Sparkle"),
            || true,
        ));
        assert!(!application_action_enabled(
            Some(sel!(closeAllWindows:)),
            || panic!("Close All validation must not inspect tab capacity"),
            || false,
            || panic!("Close All validation must not initialize Sparkle"),
            || true,
        ));
    }

    #[test]
    fn unrelated_menu_validation_is_unconditional_and_lazy() {
        assert!(application_action_enabled(
            Some(sel!(openSettings:)),
            || panic!("an unrelated item must not inspect tab capacity"),
            || panic!("an unrelated item must not inspect terminal windows"),
            || panic!("an unrelated item must not initialize Sparkle"),
            || panic!("an unrelated item must not inspect modal state"),
        ));
        assert!(application_action_enabled(
            None,
            || panic!("an item without an action must not inspect tab capacity"),
            || panic!("an item without an action must not inspect terminal windows"),
            || panic!("an item without an action must not initialize Sparkle"),
            || panic!("an item without an action must not inspect modal state"),
        ));
    }

    #[test]
    fn modal_close_boundary_disables_window_mutations_without_touching_other_services() {
        for action in [sel!(newWindow:), sel!(newTab:), sel!(closeAllWindows:)] {
            assert!(!application_action_enabled(
                Some(action),
                || true,
                || true,
                || panic!("modal validation must not initialize Sparkle"),
                || false,
            ));
        }
    }

    #[test]
    fn menu_fallback_only_rewrites_layout_changed_command_keys() {
        for (key_code, russian, expected) in [
            (keys::vk::N, "т", 'n'),
            (keys::vk::T, "е", 't'),
            (keys::vk::W, "ц", 'w'),
            (keys::vk::Q, "Й", 'q'),
            (keys::vk::H, "р", 'h'),
            (keys::vk::M, "ь", 'm'),
            (keys::vk::G, "п", 'g'),
            (keys::vk::COMMA, "б", ','),
        ] {
            assert_eq!(
                fallback_menu_character(key_code, russian, true, false),
                Some(expected)
            );
        }
        assert_eq!(
            fallback_menu_character(keys::vk::GRAVE, "]", true, false),
            Some('`')
        );

        assert_eq!(fallback_menu_character(keys::vk::N, "n", true, true), None);
        assert_eq!(fallback_menu_character(keys::vk::N, "N", true, true), None);
        assert_eq!(fallback_menu_character(keys::vk::Y, "f", true, true), None);
        assert_eq!(
            fallback_menu_character(keys::vk::N, "т", false, false),
            None
        );

        assert_eq!(
            fallback_menu_character(keys::vk::MINUS, "[", true, true),
            None,
            "Dvorak punctuation is already the logical menu key"
        );
    }

    #[test]
    fn global_target_fallback_is_limited_to_native_application_actions() {
        for action in [sel!(hide:), sel!(hideOtherApplications:), sel!(terminate:)] {
            assert!(application_owns_untargeted_action(action));
        }
        for action in [sel!(performClose:), sel!(splitRight:), sel!(copy:)] {
            assert!(!application_owns_untargeted_action(action));
        }
    }

    /// Every item in the bar, submenus included.
    ///
    /// The three sweeps below chained the four top-level tables and stopped there. That
    /// was complete while the bar was flat; `Select Split ▸` and `Resize Split ▸` made it
    /// silently partial — five items with chords, none of them checked for a duplicate,
    /// a two-character key equivalent or an unresolvable selector. Recursing is the fix
    /// that does not have to be remembered again the next time a submenu lands.
    fn every_item() -> Vec<&'static Item> {
        fn walk(items: &'static [Item], out: &mut Vec<&'static Item>) {
            for item in items {
                if item.children.is_empty() {
                    out.push(item);
                } else {
                    walk(item.children, out);
                }
            }
        }
        let mut out = Vec::new();
        for menu in [APP, FILE, EDIT, VIEW, WINDOW, HELP] {
            walk(menu, &mut out);
        }
        out
    }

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
        for item in every_item() {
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
        for item in every_item() {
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

    #[test]
    fn the_help_menu_links_to_issue_reporting_and_release_notes() {
        assert_eq!(HELP[0].title, "Report an Issue…");
        assert_eq!(HELP[0].selector, "reportIssue:");
        assert_eq!(HELP[1].title, "Release Notes");
        assert_eq!(HELP[1].selector, "viewReleaseNotes:");
    }

    #[test]
    fn the_terminal_context_menu_has_stable_native_rows() {
        let rows: Vec<_> = TERMINAL_CONTEXT
            .iter()
            .map(|item| (item.title, item.selector, item.gate))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("Copy", "copy:", ContextGate::Copy),
                ("Paste", "paste:", ContextGate::Paste),
                ("", "", ContextGate::Always),
                ("Split Right", "splitRight:", ContextGate::Always),
                ("Split Left", "splitLeft:", ContextGate::Always),
                ("Split Down", "splitDown:", ContextGate::Always),
                ("Split Up", "splitUp:", ContextGate::Always),
                ("", "", ContextGate::Always),
                ("Clear Buffer", "clearBuffer:", ContextGate::Always),
            ]
        );
        for item in TERMINAL_CONTEXT
            .iter()
            .filter(|item| !item.selector.is_empty())
        {
            assert!(
                selector_of(item.selector).is_some(),
                "`{}` names an unknown selector `{}`",
                item.title,
                item.selector
            );
        }
    }

    #[test]
    fn terminal_context_copy_and_paste_gates_are_independent() {
        for (can_copy, can_paste) in [(false, false), (true, false), (false, true), (true, true)] {
            let state = TerminalContextState {
                can_copy,
                can_paste,
            };
            assert!(ContextGate::Always.enabled(state));
            assert_eq!(ContextGate::Copy.enabled(state), can_copy);
            assert_eq!(ContextGate::Paste.enabled(state), can_paste);
        }
    }

    fn item(menu: &'static [Item], selector: &str) -> &'static Item {
        menu.iter()
            .find(|item| item.selector == selector)
            .unwrap_or_else(|| panic!("no item for `{selector}`"))
    }

    /// Both axes are discoverable. The forward directions carry iTerm2's two chords; the
    /// opposite directions remain menu-only.
    #[test]
    fn the_file_menu_lists_both_split_axes() {
        let right = item(FILE, "splitRight:");
        assert_eq!(right.key, "d");
        assert!(!right.shift && !right.option, "⌘D takes no other modifier");

        let left = item(FILE, "splitLeft:");
        assert_eq!(left.key, "", "Split Left has no chord in either app");

        let down = item(FILE, "splitDown:");
        assert_eq!(down.key, "d");
        assert!(down.shift && !down.option, "⌘⇧D opens below");

        let up = item(FILE, "splitUp:");
        assert_eq!(up.key, "", "Split Up is menu-only");
    }

    /// Ghostty's four, and the modifier each adds. `⌘W` was the only one this app had, so
    /// closing a tab of four panes meant four presses and closing a window of tabs meant
    /// hunting each tab down.
    #[test]
    fn the_close_family_widens_by_one_modifier_at_a_time() {
        for (selector, shift, option) in [
            ("performClose:", false, false),
            ("closeTab:", false, true),
            ("closeWindow:", true, false),
            ("closeAllWindows:", true, true),
        ] {
            let entry = item(WINDOW, selector);
            assert_eq!(entry.key, "w", "{selector} is a ⌘W chord");
            assert_eq!(entry.shift, shift, "{selector}: shift");
            assert_eq!(entry.option, option, "{selector}: option");
        }
    }

    /// Warp's chord for the maximize toggle, and Return is a character to AppKit.
    #[test]
    fn the_maximize_toggle_is_on_command_shift_return() {
        let entry = item(WINDOW, "toggleMaximizePane:");
        assert_eq!(entry.key, "\r");
        assert!(entry.shift && !entry.option);
    }

    /// No two items anywhere in the bar may answer the same chord: the second one is dead,
    /// and which of the two that is comes down to the order AppKit happens to search in.
    /// Across menus rather than within one, because that is how AppKit matches a key
    /// equivalent — Close ⌘W and Close Tab ⌥⌘W differ by a modifier and nothing else.
    #[test]
    fn no_chord_is_claimed_twice_in_the_whole_bar() {
        let bar: Vec<&Item> = every_item()
            .into_iter()
            .filter(|item| !item.key.is_empty())
            .collect();
        for (index, entry) in bar.iter().enumerate() {
            for other in &bar[index + 1..] {
                assert!(
                    // `control` is compared as well, and it is not decoration: without it
                    // ⌃⌘← and a plain ⌘← read as one chord, so this test would either
                    // refuse a pair that is fine or wave through a pair that is not.
                    !(other.key == entry.key
                        && other.shift == entry.shift
                        && other.option == entry.option
                        && other.control == entry.control),
                    "`{}` and `{}` claim the same chord",
                    entry.title,
                    other.title
                );
            }
        }
    }

    /// The View menu, which did not exist. Four chords lived in `view.rs` and appeared
    /// nowhere a user could read them — the three font sizes and the palette.
    #[test]
    fn the_view_menu_gives_the_font_and_palette_chords_a_home() {
        for (selector, key, shift) in [
            ("resetFontSize:", "0", false),
            // `+`, the badge a hand reaches for. `⌘=` grows the font too — the pane
            // claims both — but the menu shows the one Ghostty shows.
            ("increaseFontSize:", "+", false),
            ("decreaseFontSize:", "-", false),
            ("toggleCommandPalette:", "p", true),
        ] {
            let entry = item(VIEW, selector);
            assert_eq!(entry.key, key, "{selector}");
            assert_eq!(entry.shift, shift, "{selector}: shift");
            assert!(
                !entry.option && !entry.control,
                "{selector}: ⌘ and shift only"
            );
        }
    }

    /// `Edit ▸ Find ▸`, where Ghostty and every macOS application with a find bar put it.
    /// The original three chords were live and homeless; `R9f-03` adds the standard
    /// Use/Jump Selection pair beside them.
    #[test]
    fn the_edit_menu_carries_the_search_chords() {
        let holder = WINDOW
            .iter()
            .chain(EDIT)
            .find(|entry| entry.title == "Find")
            .expect("no Find submenu");
        assert!(
            holder.children.len() == 6,
            "Find…, Find Next, Find Previous, separator, Use Selection, Jump to Selection"
        );
        for (selector, key, shift) in [
            ("showFind:", "f", false),
            ("findNext:", "g", false),
            ("findPrevious:", "g", true),
            ("useSelectionForFind:", "e", false),
            ("jumpToSelection:", "j", false),
        ] {
            let entry = item(FIND, selector);
            assert_eq!(entry.key, key, "{selector}");
            assert_eq!(entry.shift, shift, "{selector}: shift");
        }
    }

    #[test]
    fn select_all_has_the_standard_edit_menu_home() {
        let entry = item(EDIT, "selectAll:");
        assert_eq!(entry.key, "a");
        assert!(!entry.shift && !entry.option && !entry.control);
    }

    /// The cross-window move and per-window tab-bar toggle live in Window beside
    /// Show All Tabs, so a hidden single-tab source has a discoverable return path
    /// without forcing the global always-show setting.
    #[test]
    fn the_window_menu_carries_move_tab_and_tab_bar_toggle() {
        for selector in [
            "showAllTabs:",
            "moveTabToWindow:",
            "moveTabToNewWindow:",
            "toggleTabBar:",
        ] {
            let entry = item(WINDOW, selector);
            assert!(!entry.title.is_empty(), "{selector} needs a title");
            assert!(
                selector_of(entry.selector).is_some(),
                "{selector} must resolve"
            );
        }
    }

    /// The window-scoped batch close had a responder method but no menu item, which
    /// left it reachable only by pointer from a tab's context menu.
    #[test]
    fn the_window_menu_carries_close_other_tabs() {
        let entry = item(WINDOW, "performCloseOtherTabs:");
        assert_eq!(entry.title, "Close Other Tabs");
        assert!(selector_of(entry.selector).is_some());
    }

    /// The chords that were live before `R9f-01` and had no menu home. Ghostty lists
    /// every one of them; this app answered them from `view.rs` and told nobody.
    ///
    /// Nothing here is a new binding — `⌘[`/`⌘]` and `⌥⌘←`/`⌥⌘→` all ran before this
    /// row — so what this test guards is the *badge*, and the badge is half of what the
    /// row was for: a chord a user cannot discover is a chord they do not have.
    #[test]
    fn the_window_menu_now_shows_the_split_chords_that_were_already_live() {
        let previous = item(WINDOW, "selectPreviousSplit:");
        assert_eq!(previous.key, "[");
        assert!(!previous.shift && !previous.option && !previous.control);

        let next = item(WINDOW, "selectNextSplit:");
        assert_eq!(next.key, "]");
        assert!(!next.shift && !next.option && !next.control);

        // All four `⌥⌘` arrows, which `focus_direction` has claimed all along.
        for (selector, key) in [
            ("selectSplitLeft:", "\u{f702}"),
            ("selectSplitRight:", "\u{f703}"),
            ("selectSplitAbove:", "\u{f700}"),
            ("selectSplitBelow:", "\u{f701}"),
        ] {
            let entry = item(SELECT_SPLIT, selector);
            assert_eq!(entry.key, key);
            assert!(entry.option, "{selector} is an ⌥⌘ chord");
            assert!(!entry.control && !entry.shift);
        }
    }

    /// `⌃⌘` was spent on nothing in this app before the row, so the divider chords take
    /// nothing away. Equalize applies across both axes through the same geometry path.
    #[test]
    fn the_resize_split_submenu_covers_both_axes() {
        for (selector, key) in [
            ("equalizeSplits:", "="),
            ("resizeSplitLeft:", "\u{f702}"),
            ("resizeSplitRight:", "\u{f703}"),
            ("resizeSplitUp:", "\u{f700}"),
            ("resizeSplitDown:", "\u{f701}"),
        ] {
            let entry = item(RESIZE_SPLIT, selector);
            assert_eq!(entry.key, key);
            assert!(entry.control, "{selector} is a ⌃⌘ chord");
            assert!(!entry.shift && !entry.option);
        }
    }

    /// A submenu holder carries children and no selector; a separator carries neither.
    /// The builder tells them apart by looking at the children first, and it has to:
    /// reversing the two tests turns `Select Split ▸` into a separator and drops five
    /// items out of the bar with no error anywhere.
    #[test]
    fn a_submenu_holder_is_not_a_separator() {
        let holders: Vec<&Item> = WINDOW
            .iter()
            .filter(|entry| !entry.children.is_empty())
            .collect();
        assert_eq!(holders.len(), 2, "Select Split ▸ and Resize Split ▸");
        for holder in holders {
            assert!(
                holder.selector.is_empty(),
                "a holder has no action of its own"
            );
            assert!(holder.key.is_empty(), "a holder has no chord of its own");
            assert!(
                !holder.title.is_empty(),
                "a separator is the one with no title"
            );
        }
    }

    /// The splits, the maximize and the two window closes act on whatever the keyboard is
    /// in, so they must reach it through the responder chain — a captured target would
    /// split or close the pane the menu was built around instead of the focused one.
    #[test]
    fn only_the_application_wide_items_carry_a_target() {
        for selector in [
            "splitRight:",
            "splitLeft:",
            "splitDown:",
            "splitUp:",
            "toggleMaximizePane:",
            "closeTab:",
            "closeWindow:",
            "performClose:",
            "copy:",
            // The split items act on the pane the keyboard is in, exactly like the two
            // above them. A captured target would move the divider of whichever pane the
            // menu happened to be built around.
            "selectPreviousSplit:",
            "selectNextSplit:",
            "selectSplitLeft:",
            "selectSplitRight:",
            "selectSplitAbove:",
            "selectSplitBelow:",
            "resizeSplitLeft:",
            "resizeSplitRight:",
            "resizeSplitUp:",
            "resizeSplitDown:",
            "equalizeSplits:",
        ] {
            assert!(
                !has_explicit_target(selector),
                "`{selector}` must answer from the responder chain"
            );
        }
        for selector in ["openSettings:", "newWindow:", "newTab:", "closeAllWindows:"] {
            assert!(
                has_explicit_target(selector),
                "`{selector}` has to survive a chain with no terminal on it"
            );
        }
    }
}
