//! Offscreen probe: when one window of a tab group closes, does AppKit hand the group to
//! a neighbouring tab by itself?
//!
//! W2-24 makes `exit` close the terminal, and for a window's last pane that means closing
//! the window. The owner reported the tab case — "the tab closed and focus moved to the tab on
//! the left" —
//! so the second half of it is measured here rather than assumed.
//!
//! Throwaway, and the same shape as `divider_probe`: `Prohibited` activation policy, so
//! the app cannot come forward and nothing is typed into anything.
//!
//! Run: `cargo run -p mt-shell --example tab_close_probe`

use objc2::MainThreadOnly;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow,
    NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};

/// The same tabbing identifier and style mask `app::make_window` gives a real terminal —
/// a group only forms between windows that agree on both.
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
    window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
    // Rust holds these, exactly as `EXTRA_WINDOWS` does in the app.
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

/// `performClose:` finishes through the run loop, so every reading below is taken after
/// letting it turn — a check on the next line reports the state from before the close.
fn pump(seconds: f64) {
    let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
    NSRunLoop::mainRunLoop().runUntilDate(&until);
}

fn report(what: &str, window: &NSWindow) {
    let Some(group) = window.tabGroup() else {
        println!("{what}: no tab group at all");
        return;
    };
    let titles: Vec<String> = group
        .windows()
        .iter()
        .map(|w| w.title().to_string())
        .collect();
    let selected = group
        .selectedWindow()
        .map_or_else(|| "<none>".to_string(), |w| w.title().to_string());
    println!("{what}: group {titles:?} · selected {selected}");
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    let one = make_window(mtm, "tab-one");
    let two = make_window(mtm, "tab-two");
    let three = make_window(mtm, "tab-three");

    one.makeKeyAndOrderFront(None);
    one.addTabbedWindow_ordered(&two, NSWindowOrderingMode::Above);
    two.makeKeyAndOrderFront(None);
    two.addTabbedWindow_ordered(&three, NSWindowOrderingMode::Above);
    three.makeKeyAndOrderFront(None);
    pump(0.4);
    report("three tabs", &one);

    // The middle one first: the only shape where a neighbour is a *choice* rather than
    // the one tab left standing.
    if let Some(group) = one.tabGroup() {
        group.setSelectedWindow(Some(&two));
    }
    pump(0.3);
    report("with the middle tab selected", &one);
    // What `on_close_after_child_exit` does for a window's last pane.
    two.performClose(None);
    pump(0.5);
    println!("closed tab-two · still visible: {}", two.isVisible());
    report("after closing the middle tab", &one);

    three.performClose(None);
    pump(0.5);
    println!("closed tab-three · still visible: {}", three.isVisible());
    report("after closing the rightmost tab", &one);

    println!("tab-one visible: {}", one.isVisible());
}
