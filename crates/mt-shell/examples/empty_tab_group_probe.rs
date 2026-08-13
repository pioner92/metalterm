//! Offscreen probe: does the app quit when the **last tab of a group** closes?
//!
//! `last_window_probe` measured that closing one tab of two does *not* fire
//! `applicationShouldTerminateAfterLastWindowClosed:` — correct, a window remains. It never
//! measured the case W2-24's second decision actually turns on: close the first tab, then the
//! second, with nothing else open, so no terminal window is left anywhere. Does AppKit ask?
//!
//! Two things could make it not ask, and both are true of this app's windows: a closed member
//! of a tab group might still read as visible, and every window here outlives its close
//! (`releasedWhenClosed = false`, plus the `EXTRA_WINDOWS` registry).
//!
//! Both close routes are covered, because the app uses both spellings and they must agree:
//! by default the windows go through `performClose:` — what an exiting shell's last pane does
//! (`on_close_after_child_exit`) and what `⌘W` does (`perform_close`) — and with `--close`
//! they go through `close`, the blunter call.
//!
//! Throwaway, and the same shape as `divider_probe`: `Prohibited` activation policy, so the
//! app cannot come forward and nothing is typed into anything.
//!
//! Run: `cargo run -p mt-shell --example empty_tab_group_probe`
//!      `cargo run -p mt-shell --example empty_tab_group_probe -- --close`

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

/// `--close` sends `close`; without it, `performClose:` — the call both of the app's own
/// close paths make.
fn blunt_close() -> bool {
    std::env::args().any(|arg| arg == "--close")
}

fn shut(index: usize) {
    let window = WINDOWS.with_borrow(|windows| windows[index].clone());
    if blunt_close() {
        window.close();
    } else {
        window.performClose(None);
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTEmptyGroupDelegate"]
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
        #[unsafe(method(closeFirstTab))]
        fn close_first_tab(&self) {
            println!("closing the first tab of two, nothing else open");
            shut(0);
            census("after the first tab");
        }

        /// The whole question: the group is empty after this and no window is left anywhere.
        #[unsafe(method(closeSecondTab))]
        fn close_second_tab(&self) {
            println!("closing the second tab — the last window in the process");
            shut(1);
            census("after the last tab");
        }

        /// Only reached if the app did *not* quit with its last tab.
        #[unsafe(method(verdict))]
        fn verdict(&self) {
            println!(
                "VERDICT: still running with an empty tab group — AppKit never asked, \
                 so the app would not quit"
            );
            census("at the verdict");
            std::process::exit(1);
        }
    }
);

/// `windows()` keeps a closed window that Rust still owns, so the count that matters is the
/// visible one — which is what the callback is driven by.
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
fn make_window(mtm: MainThreadMarker, title: &str) -> Retained<NSWindow> {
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
    window.setTabbingMode(NSWindowTabbingMode::Preferred);
    window.setTabbingIdentifier(ns_string!("metalterm-terminal"));
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    let delegate: Retained<ProbeDelegate> = unsafe { msg_send![ProbeDelegate::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    println!(
        "closing with {}",
        if blunt_close() {
            "close"
        } else {
            "performClose: (what the app itself calls)"
        }
    );

    let first = make_window(mtm, "tab-one");
    let second = make_window(mtm, "tab-two");
    first.makeKeyAndOrderFront(None);
    first.addTabbedWindow_ordered(&second, NSWindowOrderingMode::Above);
    second.makeKeyAndOrderFront(None);
    WINDOWS.with_borrow_mut(|windows| {
        windows.push(first);
        windows.push(second);
    });
    census("a tab group of two");

    for (selector, delay) in [
        (sel!(closeFirstTab), 0.6f64),
        (sel!(closeSecondTab), 1.4),
        (sel!(verdict), 2.4),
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
