//! The window class a terminal tab lives in.
//!
//! It exists because of a measurement, not a preference. AppKit **retargets every item of
//! the tab context menu to the window of the tab that was right-clicked** — including the
//! `Rename Tab…` item this app appends (`tabmenu`, and `examples/tab_menu_probe.rs` for the
//! reading). A target this app sets is overwritten, so the action is always delivered to an
//! `NSWindow`; a plain one does not answer it, automatic menu validation sees that, and the
//! item ships **grey**. That is exactly what happened.
//!
//! Making the terminal's windows a subclass that answers the selector fixes the grey and
//! pays for itself twice: `self` inside the method *is* the right-clicked tab, so naming the
//! tab needs no hit-testing of the pointer against tab buttons, and it is right for a tab
//! that is not the selected one — which is the case any coordinate-guessing gets wrong.
//!
//! The same subclass is the narrowest reliable place to intercept native tab-menu actions
//! and the window delegate's close request. The settings window is not one of these and
//! needs nothing from this file.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowDelegate, NSWindowStyleMask};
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
        /// `Rename Tab…`. Reached because AppKit made this window the item's target, which
        /// is also what makes `self` the tab the user actually right-clicked.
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

        /// AppKit retargets the native tab menu to the right-clicked window. Handling its
        /// multi-tab action here gives the whole operation one confirmation and preserves
        /// the clicked tab, even when it is not selected.
        #[unsafe(method(performCloseOtherTabs:))]
        fn perform_close_other_tabs(&self, _sender: Option<&AnyObject>) {
            guard("performCloseOtherTabs:", || {
                crate::close::request_other_tabs(self);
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
