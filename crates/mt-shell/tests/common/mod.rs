//! The window fixture the shell's window-level tests share.
//!
//! Everything here builds the same shape `app::make_window` builds, parked far off screen
//! under `Prohibited` activation policy, so a test run puts nothing on the developer's
//! display and touches no other application.

use std::rc::Rc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::{MainThreadOnly, Message};
use objc2_app_kit::{NSBackingStoreType, NSView, NSWindow, NSWindowStyleMask, NSWindowTabbingMode};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};

use mt_gpu::{GpuContext, Renderer};
use mt_shell::TerminalView;

/// Let the run loop run, so AppKit finishes the layout and teardown it defers.
pub fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

/// Run AppKit until `ready` holds or `timeout` passes, and say which. Sleeping the main
/// thread would stop the display link, the PTY pump and the layout callbacks that make the
/// condition true, so this pumps between polls instead.
pub fn wait_until(timeout: f64, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        pump(0.02);
    }
    ready()
}

/// How long a window is given to finish the teardown AppKit defers past `close`.
///
/// A closed window's views are released on a later run-loop turn, and a callback raised
/// from that teardown is exactly the crash class these suites exist to catch, so the run
/// loop has to turn a few times after every close. It does not have to turn for 350 ms:
/// that was the figure before anyone measured, and at one fixture per scenario it was the
/// largest single cost in the suite — 120 scenarios × (0.35 s to open + 0.35 s to close +
/// 0.3 s between scenarios) was 120 s of a 156 s run in which nothing was being tested.
/// 100 ms is six or more display-link ticks and several autorelease-pool drains, and the
/// guard-failure counts came out the same as at 350 ms over repeated runs.
pub const TEARDOWN_PUMP: f64 = 0.1;

/// Shells this process is the parent of. `pgrep` never matches itself, so this counts the
/// sessions and nothing else — a pane whose child outlived it shows up here.
pub fn live_shells() -> usize {
    std::process::Command::new("pgrep")
        .args(["-P", &std::process::id().to_string()])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).lines().count())
        .unwrap_or(usize::MAX)
}

fn collect_panes(view: &NSView, out: &mut Vec<Retained<TerminalView>>) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        out.push(pane.retain());
        return;
    }
    for sub in view.subviews() {
        collect_panes(&sub, out);
    }
}

/// Every `TerminalView` in `window`, however deeply the splits nest — `split_terminal`
/// builds two-child splits and nests them, so depth grows with each split.
pub fn panes(window: &NSWindow) -> Vec<Retained<TerminalView>> {
    let mut out = Vec::new();
    if let Some(content) = window.contentView() {
        collect_panes(&content, &mut out);
    }
    out
}

/// A window with one live pane in it, on screen but not where anyone can see it.
pub struct Fixture {
    pub window: Retained<NSWindow>,
    pub pane: Retained<TerminalView>,
}

impl Fixture {
    pub fn new(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, title: &str) -> Self {
        Self::with_size(mtm, ctx, title, NSSize::new(900.0, 600.0))
    }

    /// The product's minimum window (`app.rs`), for scenarios whose checks ignore geometry.
    pub fn compact(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, title: &str) -> Self {
        Self::with_size(mtm, ctx, title, NSSize::new(400.0, 240.0))
    }

    fn with_size(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, title: &str, size: NSSize) -> Self {
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(-9000.0, -9000.0), size),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str(title));
        window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
        unsafe { window.setReleasedWhenClosed(false) };

        let renderer = Renderer::new(Rc::clone(ctx), 2.0).expect("no renderer");
        let pane = TerminalView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), size), renderer);
        mt_shell::window_background::install(&window, &pane, mtm);
        window.makeFirstResponder(Some(&pane));

        // Production terminal windows permanently opt out of AppKit tab groups. Keep the
        // fixture under the same contract so New Tab exercises the in-window controller
        // and no later fixture can be merged automatically by the WindowServer.
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        window.makeKeyAndOrderFront(None);

        // The session, because the renderer only draws once it has one, and the display
        // link, because it owns drawable acquisition — a pane without one cannot reproduce
        // anything that goes wrong around `nextDrawable`. `app::install_terminal`'s order.
        pane.start_clock();
        pane.start_display_link();
        // Ready means the display link has ticked: the session is already live
        // (`start_clock` spawns it synchronously), and a tick proves the link is attached
        // to the layer and driving the pane. **Ticks, not submitted frames** — a window
        // parked at −9000 never acquires a drawable, so `submitted_frames` stays 0 for the
        // whole run (every resize report says `frames 0/N`) and waiting on it is a 2 s
        // timeout per fixture. A fixed 350 ms wait was standing in for this and was over
        // by an order of magnitude; the cap stays generous for a loaded machine.
        let pane_ref = &pane;
        wait_until(2.0, || pane_ref.resize_snapshot().display_ticks > 0);
        Self { window, pane }
    }

    pub fn panes(&self) -> Vec<Retained<TerminalView>> {
        panes(&self.window)
    }

    /// Closes whatever is still open. A scenario may already have closed the window
    /// through the code under test, which is not a failure — that is the point of it.
    pub fn close(self) {
        if self.window.isVisible() {
            self.window.close();
        }
        pump(TEARDOWN_PUMP);
    }
}
