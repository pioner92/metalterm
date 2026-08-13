//! The window fixture the shell's window-level tests share.
//!
//! Everything here builds the same shape `app::make_window` builds, parked far off screen
//! under `Prohibited` activation policy, so a test run puts nothing on the developer's
//! display and touches no other application.

use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{MainThreadOnly, Message};
use objc2_app_kit::{
    NSBackingStoreType, NSView, NSWindow, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};

use mt_gpu::{GpuContext, Renderer};
use mt_shell::TerminalView;

/// Let the run loop run, so AppKit finishes the layout and teardown it defers.
pub fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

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
        let size = NSSize::new(900.0, 600.0);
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
        window.setContentView(Some(&pane));
        window.makeFirstResponder(Some(&pane));

        // Shown in `.preferred`, AppKit folds every new window into whichever
        // `metalterm-terminal` group is already up, and a fixture would silently join the
        // last one — `close_family_probe` measured that. Ordering front in `.disallowed`
        // and restoring `.preferred` afterwards leaves the window free-standing while
        // still letting the app's own New Tab group with it.
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        window.makeKeyAndOrderFront(None);
        window.setTabbingMode(NSWindowTabbingMode::Preferred);

        // The session, because the renderer only draws once it has one, and the display
        // link, because it owns drawable acquisition — a pane without one cannot reproduce
        // anything that goes wrong around `nextDrawable`. `app::install_terminal`'s order.
        pane.start_clock();
        pane.start_display_link();
        pump(0.35);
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
        pump(0.35);
    }
}
