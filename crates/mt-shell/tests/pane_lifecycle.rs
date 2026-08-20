//! Does a split survive its own view-tree surgery?
//!
//! The first `⌘D` moves the pane that is currently the window's *content view* into a
//! freshly built `NSSplitView` that is not in a window yet, so AppKit sends that pane
//! `viewDidMoveToWindow` with **no window**, halfway through `addSubview:`. The second
//! `⌘D` does the opposite — it hangs a new split inside a parent that is already in the
//! window, so the panes arrive *into* one. Both directions run every override
//! `TerminalView` has, and every one of those runs inside `view::guard`, which swallows
//! what goes wrong. So "it did not crash" proves nothing here: the reading is
//! `guard_failures()`.
//!
//! This test exists because `7be6630` reached master with a deterministic abort on the
//! very first `⌘D`. It made `resize_drawable` draw a frame on *every* geometry change
//! rather than only during a live resize — including the window-less one above — and the
//! resulting Objective-C exception unwound into `catch_unwind`, which cannot catch a
//! foreign exception and aborts the process. 146 mt-shell unit tests passed over that
//! commit. Not one of them put a `TerminalView` in a window, so not one of them could
//! have caught it. This one does.
//!
//! `harness = false`: AppKit is main-thread only, and libtest runs each `#[test]` on a
//! spawned thread, where `MainThreadMarker::new()` is `None`.
//!
//! The window is parked far off screen under `Prohibited` activation policy: nothing
//! appears, and no keystroke is synthesised — the two split commands are sent as the
//! selectors the menu items and the chords both carry, so this is the shipped path.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSPasteboardTypeFileURL,
    NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};

use mt_gpu::{GpuContext, Renderer, DRAWABLE_FORMAT};
use mt_shell::view::guard_failures;
use mt_shell::TerminalView;

fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

/// Every `TerminalView` under `view`, however deeply the splits nest. `split_terminal`
/// builds two-child splits and nests them, so depth grows with each `⌘D`.
fn panes_under(view: &NSView, out: &mut Vec<Retained<TerminalView>>) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        out.push(pane.retain());
        return;
    }
    for sub in view.subviews() {
        panes_under(&sub, out);
    }
}

fn panes(window: &NSWindow) -> Vec<Retained<TerminalView>> {
    let mut out = Vec::new();
    if let Some(content) = window.contentView() {
        panes_under(&content, &mut out);
    }
    out
}

/// How many panes have registered for a file drag.
fn panes_accepting_files(window: &NSWindow) -> usize {
    // SAFETY: AppKit initializes this process-wide constant.
    let file_url = unsafe { NSPasteboardTypeFileURL };
    panes(window)
        .iter()
        .filter(|pane| pane.registeredDraggedTypes().iter().any(|ty| &*ty == file_url))
        .count()
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let size = NSSize::new(900.0, 600.0);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(-9000.0, -9000.0), size),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("pane-lifecycle"));
    unsafe { window.setReleasedWhenClosed(false) };

    let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("no renderer");
    let first = TerminalView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), size), renderer);
    window.setContentView(Some(&first));
    window.makeFirstResponder(Some(&first));
    // On screen, off screen: the layer has to be real, or `resize_drawable` never gets
    // past its one-pixel floor and the callback under test does nothing at all.
    window.makeKeyAndOrderFront(None);
    // Both, in `app::install_terminal`'s order. The session matters because the renderer
    // only draws once it has one; the display link matters more — it is what owns drawable
    // acquisition, so a pane without one cannot reproduce the raise at all. A first version
    // of this test skipped it and watched the first split come back clean.
    first.start_clock();
    first.start_display_link();
    pump(0.6);

    let mut problems: Vec<String> = Vec::new();
    let mut expect = |what: &str, ok: bool, detail: String| {
        println!("{} {what}: {detail}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            problems.push(format!("{what}: {detail}"));
        }
    };

    expect(
        "a window with one pane is quiet",
        guard_failures() == 0 && panes(&window).len() == 1,
        format!(
            "{} panes, {} guard failures",
            panes(&window).len(),
            guard_failures()
        ),
    );

    // ⌘D #1 — the content view is moved *out* of the window into a detached split.
    let _: () = unsafe { msg_send![&*first, splitRight: std::ptr::null::<AnyObject>()] };
    pump(0.6);
    expect(
        "the first split leaves the boundary clean",
        guard_failures() == 0,
        format!("{} guard failures (want 0)", guard_failures()),
    );
    expect(
        "the first split produced two panes",
        panes(&window).len() == 2,
        format!("{} panes (want 2)", panes(&window).len()),
    );

    // ⌘D #2 — a split nested inside a parent that is *already* in the window, so the two
    // panes move in rather than out. The other half of the same surgery.
    let before = guard_failures();
    if let Some(second) = panes(&window).last() {
        let _: () = unsafe { msg_send![&**second, splitRight: std::ptr::null::<AnyObject>()] };
    }
    pump(0.6);
    expect(
        "the nested split leaves the boundary clean",
        guard_failures() == before,
        format!(
            "{} new guard failures (want 0)",
            guard_failures() - before
        ),
    );
    expect(
        "the nested split produced three panes",
        panes(&window).len() == 3,
        format!("{} panes (want 3)", panes(&window).len()),
    );

    // A pane that is not a drop target fails silently — the drag just shows a no-entry
    // cursor over that half of the window, and nothing anywhere reports it. Registration
    // happens in `TerminalView::new`, and a split builds its new pane through the same
    // constructor, but "the same constructor" is exactly what a refactor changes quietly.
    let accepting = panes_accepting_files(&window);
    expect(
        "every pane in the split tree accepts a file drag",
        accepting == 3,
        format!("{accepting} of {} panes registered", panes(&window).len()),
    );

    // ⌘W on a pane that is not the whole window: the tree collapses back the other way,
    // which is the geometry change that used to stretch the surviving pane's last frame.
    let before = guard_failures();
    if let Some(pane) = panes(&window).last() {
        let _: () = unsafe { msg_send![&**pane, performClose: std::ptr::null::<AnyObject>()] };
    }
    pump(0.6);
    expect(
        "closing a pane leaves the boundary clean",
        guard_failures() == before,
        format!(
            "{} new guard failures (want 0)",
            guard_failures() - before
        ),
    );
    expect(
        "closing a pane left two",
        panes(&window).len() == 2,
        format!("{} panes (want 2)", panes(&window).len()),
    );

    if problems.is_empty() {
        println!("\npane lifecycle: split, nest and close raised nothing at the ObjC boundary");
    } else {
        eprintln!("\npane lifecycle: {} failed", problems.len());
        for problem in &problems {
            eprintln!("  - {problem}");
        }
        std::process::exit(1);
    }
}
