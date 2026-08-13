//! Offscreen probe: when does AppKit ask
//! `applicationShouldTerminateAfterLastWindowClosed:`, and what counts as "a window"?
//!
//! W2-24's second decision makes the app quit with its last window. Three things had to be
//! measured rather than assumed:
//!
//! 1. **a tab is a window.** A tab group is N separate `NSWindow`s and only the selected one
//!    is on screen, so closing one tab of two must not read as "the last window closed" —
//!    that is exactly the case the owner reported, and quitting there would be the opposite
//!    of what was asked;
//! 2. a still-open settings window must keep the app alive — the app must not quit out from
//!    under an open Settings;
//! 3. `setReleasedWhenClosed(false)` plus the `EXTRA_WINDOWS` registry must not make AppKit
//!    believe a closed window is still open, which would stop the app quitting at all.
//!
//! Every window here is built as `app::make_window` builds a real one, and they are held in a
//! `Vec<Retained<NSWindow>>` the way `EXTRA_WINDOWS` holds them.
//!
//! Throwaway, and the same shape as `divider_probe`: `Prohibited` activation policy, so the
//! app cannot come forward and nothing is typed into anything.
//!
//! Run: `cargo run -p mt-shell --example last_window_probe`

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType,
    NSWindow, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSPoint, NSRect, NSSize, NSString, ns_string,
};

thread_local! {
    /// Held past their close exactly as `EXTRA_WINDOWS` holds a real one.
    static WINDOWS: RefCell<Vec<Retained<NSWindow>>> = const { RefCell::new(Vec::new()) };
}

fn window(index: usize) -> Retained<NSWindow> {
    WINDOWS.with_borrow(|windows| windows[index].clone())
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTProbeDelegate"]
    struct ProbeDelegate;

    unsafe impl NSObjectProtocol for ProbeDelegate {}

    unsafe impl NSApplicationDelegate for ProbeDelegate {
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate(&self, _app: &NSApplication) -> bool {
            println!("  AppKit asked applicationShouldTerminateAfterLastWindowClosed:");
            true
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _note: &NSNotification) {
            println!("  the app is terminating");
        }
    }

    impl ProbeDelegate {
        /// One tab of a group of two, and nothing else open. If a tab does not count as a
        /// window the app quits here and nothing below is ever printed.
        #[unsafe(method(closeSecondTab))]
        fn close_second_tab(&self) {
            println!("closing one tab of two, nothing else open");
            window(1).close();
            census("just after the tab closed");
        }

        /// Opens the settings stand-in, then closes the last terminal window under it.
        #[unsafe(method(closeLastTerminal))]
        fn close_last_terminal(&self) {
            println!("opening settings, then closing the last terminal window");
            let settings = make_window(
                MainThreadMarker::new().expect("main thread"),
                "settings",
                false,
            );
            settings.makeKeyAndOrderFront(None);
            WINDOWS.with_borrow_mut(|windows| windows.push(settings));
            window(0).close();
            census("just after the last terminal window closed");
        }

        #[unsafe(method(closeSettings))]
        fn close_settings(&self) {
            println!("closing the settings window — the last one");
            window(2).close();
            census("just after the last window closed");
        }

        /// Only reached if the app did *not* quit with its last window.
        #[unsafe(method(verdict))]
        fn verdict(&self) {
            println!("STILL RUNNING with every window closed — the app did not quit");
            std::process::exit(1);
        }
    }
);

/// What `NSApp` thinks it has. `windows()` keeps a closed window that Rust still owns, so the
/// count that matters is the visible one — which is what the callback is driven by.
fn census(what: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let all = app.windows();
    let visible: Vec<String> = all
        .iter()
        .filter(|w| w.isVisible())
        .map(|w| w.title().to_string())
        .collect();
    println!(
        "  {what}: {} in NSApp.windows(), {} visible {visible:?}",
        all.len(),
        visible.len()
    );
}

/// `app::make_window`'s shape: same style mask, same tabbing identifier, and the same
/// `releasedWhenClosed = false` that makes Rust the owner.
fn make_window(mtm: MainThreadMarker, title: &str, tabbing: bool) -> Retained<NSWindow> {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(600.0, 400.0));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str(title));
    if tabbing {
        window.setTabbingMode(NSWindowTabbingMode::Preferred);
        window.setTabbingIdentifier(ns_string!("metalterm-terminal"));
    } else {
        // The settings window is one per process and joins no tab group.
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    }
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    let delegate: Retained<ProbeDelegate> = unsafe { msg_send![ProbeDelegate::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let first = make_window(mtm, "tab-one", true);
    let second = make_window(mtm, "tab-two", true);
    first.makeKeyAndOrderFront(None);
    first.addTabbedWindow_ordered(&second, NSWindowOrderingMode::Above);
    second.makeKeyAndOrderFront(None);
    WINDOWS.with_borrow_mut(|windows| {
        windows.push(first);
        windows.push(second);
    });
    census("a tab group of two");

    for (selector, delay) in [
        (sel!(closeSecondTab), 0.6f64),
        (sel!(closeLastTerminal), 1.4),
        (sel!(closeSettings), 2.2),
        (sel!(verdict), 3.0),
    ] {
        unsafe {
            let _: () = msg_send![
                &*delegate,
                performSelector: selector,
                withObject: std::ptr::null::<objc2::runtime::AnyObject>(),
                afterDelay: delay,
            ];
        }
    }

    app.run();
}
