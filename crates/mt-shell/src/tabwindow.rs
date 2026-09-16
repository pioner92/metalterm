//! The one-window host for a custom terminal tab set.
//!
//! The subclass owns only window-level selectors: custom header menu actions, close policy,
//! and secure restoration. Tab identity and pane ownership remain in `TabController`; the
//! settings window is not this subclass and receives none of these terminal actions.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSMenuItem, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSCoder, NSRect};

use crate::view::{guard, guard_with};

define_class!(
    // SAFETY: `NSWindow` is designed to be subclassed, no method below overrides one of its
    // own, and this type has no `Drop`.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTTerminalWindow"]
    pub struct TerminalWindow;

    unsafe impl NSObjectProtocol for TerminalWindow {}

    unsafe impl NSWindowDelegate for TerminalWindow {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, sender: &NSWindow) -> bool {
            guard_with("windowShouldClose:", false, || {
                crate::close::window_should_close(sender)
            })
        }

        /// Adds the pane tree to AppKit's own frame/tab/Space archive. The callback runs
        /// only when AppKit persists invalidated restorable state, never during drawing.
        #[unsafe(method(window:willEncodeRestorableState:))]
        unsafe fn window_will_encode_restorable_state(
            &self,
            window: &NSWindow,
            state: &NSCoder,
        ) {
            guard("window:willEncodeRestorableState:", || {
                crate::window_restore::encode_window(window, state);
            });
        }
    }

    impl TerminalWindow {
        /// `Rename Tab…`, explicitly targeted by the custom header after it selects the
        /// right-clicked stable tab.
        #[unsafe(method(renameTab:))]
        fn rename_tab(&self, _sender: Option<&AnyObject>) {
            // Returns `()`, so the fallback is "the menu item did nothing" — a dead click,
            // which is what the user already gets when a panic aborts, minus the abort (#59).
            guard("renameTab:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::tabmenu::rename_window(mtm, self);
                }
            });
        }

        /// The custom header targets the tab that was actually clicked. Going through the
        /// tab close pipeline preserves split/process confirmation and batch resolution;
        /// a direct `performClose:` would collapse those distinct policies.
        #[unsafe(method(closeTab:))]
        fn close_tab(&self, _sender: Option<&AnyObject>) {
            guard("closeTab:", || {
                crate::close::request_tab(self);
            });
        }

        /// AppKit's own `moveTabToNewWindow:` addresses native tab groups, which these
        /// windows never form, so it answered and did nothing. Handling it here gives the
        /// Window menu and keyboard users the same live transfer the pointer tear-off
        /// performs: the session, scrollback and splits move; nothing is respawned.
        #[unsafe(method(moveTabToNewWindow:))]
        fn move_tab_to_new_window(&self, _sender: Option<&AnyObject>) {
            guard("moveTabToNewWindow:", || {
                if let Some(id) = crate::window_background::selected_tab_id(self) {
                    let _ = crate::app::move_tab_to_new_window(self, id);
                }
            });
        }

        /// Window › Close Other Tabs keeps the selected tab. Handling the batch here gives
        /// it one confirmation; a tab's context menu targets its own tab instead, through
        /// `closeOtherContextTabs:` on the header.
        #[unsafe(method(performCloseOtherTabs:))]
        fn perform_close_other_tabs(&self, _sender: Option<&AnyObject>) {
            guard("performCloseOtherTabs:", || {
                crate::close::request_other_tabs(self);
            });
        }

        /// Native macOS entry point for the complete custom-tab list. The header builds
        /// the menu only while it is open, so windows with 50 tabs pay no idle cost.
        /// Works from a hidden single-tab strip as well: the anchor falls back to plus.
        #[unsafe(method(showAllTabs:))]
        fn show_all_tabs(&self, _sender: Option<&AnyObject>) {
            guard("showAllTabs:", || {
                let _ = crate::window_background::show_all_tabs(self);
            });
        }

        /// Keeps Window-menu commands truthful when this window receives the action
        /// directly rather than through a focused terminal pane.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> Bool {
            guard_with("validateMenuItem:", Bool::NO, || {
                let Some(action) = item.action() else {
                    return Bool::YES;
                };
                if action == sel!(toggleTabBar:) {
                    return Bool::new(
                        crate::window_background::validate_single_tab_visibility_menu_item(
                            self, item,
                        ),
                    );
                }
                if action == sel!(moveTabToWindow:) {
                    return Bool::new(
                        MainThreadMarker::new().is_some_and(|mtm| {
                            crate::tabmenu::has_move_tab_destination(mtm, self)
                        }),
                    );
                }
                if action == sel!(moveTabToNewWindow:) {
                    return Bool::new(crate::app::can_move_tab_to_new_window(self));
                }
                // NSWindow answers NO for selectors it does not know, which would leave
                // this item permanently disabled; the rule matches the context menu's.
                if action == sel!(performCloseOtherTabs:) {
                    return Bool::new(
                        !crate::close::confirmation_pending()
                            && self.attachedSheet().is_none()
                            && crate::window_background::tab_count(self) > 1,
                    );
                }
                // NSWindow implements NSMenuItemValidation for its standard Close,
                // Minimize and Zoom actions. Do not make those items permanently enabled
                // merely because this subclass validates the two custom tab commands.
                unsafe { msg_send![super(self), validateMenuItem: item] }
            })
        }

        /// Per-window visible-tab toggle for the hidden single-tab header. Global
        /// `Always show tabs` stays off; the flag reveals this window's own strip and
        /// synchronously repartitions its fixed outer content frame.
        #[unsafe(method(toggleTabBar:))]
        fn toggle_tab_bar(&self, _sender: Option<&AnyObject>) {
            guard("toggleTabBar:", || {
                crate::window_background::toggle_single_tab_visibility(self);
            });
        }

        /// Keyboard-accessible cross-window move for the selected tab. The context menu
        /// path above names windows directly; this native Window-menu entry opens the
        /// same all-tabs list, whose rows then offer the identical submenu.
        #[unsafe(method(moveTabToWindow:))]
        fn move_tab_to_window(&self, _sender: Option<&AnyObject>) {
            guard("moveTabToWindow:", || {
                if let Some(mtm) = MainThreadMarker::new() {
                    let _ = crate::tabmenu::show_move_tab_menu(mtm, self);
                }
            });
        }

        #[unsafe(method(moveSelectedTabToWindow:))]
        fn move_selected_tab_to_window(&self, sender: &objc2_app_kit::NSMenuItem) {
            guard("moveSelectedTabToWindow:", || {
                let _ = crate::tabmenu::move_menu_tab_to_window(self, sender);
            });
        }

        /// Delayed resolver for the native tab-group close batch. See `close.rs`.
        #[unsafe(method(resolvePendingTabGroupClose))]
        fn resolve_pending_tab_group_close(&self) {
            guard("resolvePendingTabGroupClose", || {
                crate::close::resolve_native_tab_group_close(self);
            });
        }
    }
);

impl TerminalWindow {
    /// As `NSWindow::initWithContentRect_styleMask_backing_defer`, on this subclass.
    ///
    /// Spelled with `msg_send!` because the generated binding is typed to `NSWindow`'s own
    /// `Self` and will not take an `Allocated<TerminalWindow>`.
    pub fn new(mtm: MainThreadMarker, frame: NSRect, style: NSWindowStyleMask) -> Retained<Self> {
        // `set_ivars` is what turns the `Allocated` into the form `msg_send![super(..)]`
        // accepts, even with no ivars to set.
        let this = Self::alloc(mtm).set_ivars(());
        let window: Retained<Self> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        window.setDelegate(Some(ProtocolObject::from_ref(&*window)));
        window
    }
}
