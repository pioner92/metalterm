//! The window class a terminal tab lives in, and the one thing it does that `NSWindow`
//! does not: answer `renameTab:`.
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
//! Nothing else about the window changes. The settings window is not one of these and needs
//! nothing from this file.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{MainThreadMarker, NSRect};

use crate::view::guard;

define_class!(
    // SAFETY: `NSWindow` is designed to be subclassed, no method below overrides one of its
    // own, and this type has no `Drop`.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTTerminalWindow"]
    pub struct TerminalWindow;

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
        unsafe {
            msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        }
    }
}
