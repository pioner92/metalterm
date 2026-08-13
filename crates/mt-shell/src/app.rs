//! Application bootstrap: window, view, and the startup failure path.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType,
    NSScreen, NSWindow, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

use crate::view::TerminalView;

/// Default window size. The handoff's prototype frame is 1240×772 (README, "The two
/// surfaces"); in the real app this is just the initial size of a normal resizable
/// macOS window.
const DEFAULT_SIZE: NSSize = NSSize::new(1240.0, 772.0);

thread_local! {
    /// Native tab groups retain their windows in AppKit, but keeping explicit Rust
    /// owners makes the lifetime unambiguous across the FFI boundary.
    static EXTRA_WINDOWS: RefCell<Vec<Retained<NSWindow>>> = const { RefCell::new(Vec::new()) };

    /// Device, queue, shader library, pipelines and glyph atlases, shared by every
    /// terminal in the process. Thread-local rather than global because all of it is
    /// main-thread-only by construction.
    static CONTEXT: RefCell<Option<Rc<GpuContext>>> = const { RefCell::new(None) };

    /// Every terminal view currently on screen, so a settings change reaches all of them
    /// at once instead of one `mtime` poll at a time.
    static LIVE_VIEWS: RefCell<Vec<Retained<TerminalView>>> = const { RefCell::new(Vec::new()) };
}

/// Adds a view to the broadcast list. Identity is the pointer: `viewDidMoveToWindow` can
/// fire more than once for one view, and two registrations would adopt twice.
pub(crate) fn register_view(view: &TerminalView) {
    LIVE_VIEWS.with_borrow_mut(|views| {
        if !views.iter().any(|existing| std::ptr::eq(&**existing, view)) {
            views.push(view.retain());
        }
    });
}

pub(crate) fn unregister_view(view: &TerminalView) {
    LIVE_VIEWS.with_borrow_mut(|views| views.retain(|existing| !std::ptr::eq(&**existing, view)));
}

/// Tells every terminal to re-read the settings.
///
/// Cloned out of the cell first: adopting can regrid a terminal, which reaches back into
/// AppKit, and none of that may run while the registry itself is borrowed.
pub(crate) fn broadcast_settings() {
    let views = LIVE_VIEWS.with_borrow(|views| views.clone());
    for view in views {
        view.adopt_settings();
    }
}

/// The shared GPU context, built on first use.
///
/// A tab or split that cannot reach this has nothing to draw with, so the error is
/// reported where it happens rather than papered over.
pub(crate) fn context() -> Option<Rc<GpuContext>> {
    CONTEXT.with_borrow_mut(|slot| {
        if let Some(ctx) = slot {
            return Some(Rc::clone(ctx));
        }
        match GpuContext::new(DRAWABLE_FORMAT) {
            Ok(ctx) => {
                *slot = Some(Rc::clone(&ctx));
                Some(ctx)
            }
            Err(error) => {
                eprintln!("metalterm: cannot create the Metal context: {error}");
                None
            }
        }
    })
}

/// Runs the application. Returns only when the user quits.
pub fn run() {
    let mtm = MainThreadMarker::new().expect("mt-shell::run must be called on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // Before the first window: a chord that is not in the menu when a window which is not
    // a terminal becomes key is a chord that does nothing at all.
    crate::menu::install(mtm, &app);

    // Startup failures are reported and exit non-zero; they never panic (spec §6).
    // The window is not on screen yet, so take the main screen's scale; the view
    // re-creates the atlas if it lands on a display with a different one.
    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |s| s.backingScaleFactor());
    let Some(ctx) = context() else {
        fatal(mtm, "Metalterm cannot start", "no Metal context");
        return;
    };
    let renderer = match Renderer::new(ctx, scale) {
        Ok(r) => r,
        Err(e) => {
            fatal(mtm, "Metalterm cannot start", &e.to_string());
            return;
        }
    };

    // Which panels this machine has, and what each can do. A window opens on the main
    // screen, which is not necessarily the fastest one.
    for screen in NSScreen::screens(mtm) {
        let frame = screen.frame();
        eprintln!(
            "mt-shell: screen {:.0}x{:.0} at up to {} Hz",
            frame.size.width,
            frame.size.height,
            screen.maximumFramesPerSecond()
        );
    }

    if !renderer.gpu_timing_available() {
        eprintln!("metalterm: GPU timestamp counters unavailable; the HUD will show 0 GPU ms");
    }

    let frame = NSRect::new(NSPoint::new(0.0, 0.0), DEFAULT_SIZE);
    let (window, restored) = make_window(mtm, frame, true);
    let view = TerminalView::new(mtm, frame, renderer);
    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));

    // An explicit bring-up placement outranks the restored frame: a saved frame on
    // another display would otherwise make `MT_PREFER_MAX_REFRESH` measure the wrong
    // panel with nothing said about it.
    if !center_on_requested_screen_for_bring_up(&window, mtm) && !restored {
        window.center();
    }
    window.makeKeyAndOrderFront(None);
    if std::env::var_os("MT_FORCE_ACTIVE").is_some() {
        // Bring-up runs are launched from another foreground app. Keep their test
        // window visible so macOS does not throttle its display link as occluded.
        window.orderFrontRegardless();
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    } else {
        app.activate();
    }

    // Only now does the view have a screen, which is what the display link binds to.
    view.start_clock();
    view.start_display_link();
    view.arm_bring_up_deadline();

    // `MT_SETTINGS_WINDOW=1` opens the settings window at startup. Bring-up only, and the
    // same reason `MT_INPUT` and `MT_ELEMENT` exist: the window is otherwise reachable
    // only by a chord, so nothing about it could be checked without a hand on a keyboard.
    if std::env::var_os("MT_SETTINGS_WINDOW").is_some() {
        crate::settings_window::open_or_focus(mtm);
    }

    // `MT_SPLITS=n` splits n times and reports the surviving pane count — see
    // `TerminalView::split_for_bring_up`.
    if let Some(count) = std::env::var("MT_SPLITS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
    {
        view.split_for_bring_up(count);
    }

    if std::env::var_os("MT_RUN_SECONDS").is_some() {
        // Lets a bring-up script capture exactly this window and nothing else.
        println!("window-number {}", window.windowNumber());
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }

    app.run();
}

/// Moves a bring-up window to an explicitly requested display before its display
/// link is created. Normal launches retain AppKit's usual main-screen placement.
fn center_on_requested_screen_for_bring_up(window: &NSWindow, mtm: MainThreadMarker) -> bool {
    let prefer_fastest = std::env::var_os("MT_PREFER_MAX_REFRESH").is_some();
    let prefer_slowest = std::env::var_os("MT_PREFER_MIN_REFRESH").is_some();
    if !prefer_fastest && !prefer_slowest {
        return false;
    }

    let screens = NSScreen::screens(mtm);
    let screen = if prefer_fastest {
        screens
            .iter()
            .max_by_key(|screen| screen.maximumFramesPerSecond())
    } else {
        screens
            .iter()
            .min_by_key(|screen| screen.maximumFramesPerSecond())
    };
    let Some(screen) = screen else {
        return false;
    };

    let visible = screen.visibleFrame();
    // `MT_WINDOW_SIZE=WxH` sizes the bring-up window, so a measurement can cover a grid
    // other than `DEFAULT_SIZE`'s. Clamped to the screen it is about to be centred on.
    if let Ok(spec) = std::env::var("MT_WINDOW_SIZE")
        && let Some((w, h)) = spec.split_once('x')
        && let (Ok(w), Ok(h)) = (w.trim().parse::<f64>(), h.trim().parse::<f64>())
    {
        window.setContentSize(NSSize::new(
            w.min(visible.size.width),
            h.min(visible.size.height),
        ));
    }
    let size = window.frame().size;
    window.setFrameOrigin(NSPoint::new(
        visible.origin.x + (visible.size.width - size.width) * 0.5,
        visible.origin.y + (visible.size.height - size.height) * 0.5,
    ));
    eprintln!(
        "mt-shell: bring-up window placed on {:.0}x{:.0} screen at up to {} Hz",
        screen.frame().size.width,
        screen.frame().size.height,
        screen.maximumFramesPerSecond()
    );
    true
}

/// The lowest saved-frame slot no window on screen is currently using.
///
/// Recycled rather than counted up. A monotonic counter writes a fresh
/// `NSWindow Frame metalterm-window-N` key into the user's defaults for every window they
/// ever open in a session, and never reads most of them again — and it makes "the second
/// window" name a different window in every session, because the number depends on how
/// many windows happened to be opened and closed before it.
///
/// Read off the live window list rather than tracked in a counter, so closing a window
/// frees its slot without needing a delegate to notice.
fn next_frame_slot(mtm: MainThreadMarker) -> u32 {
    let windows = NSApplication::sharedApplication(mtm).windows();
    (0u32..).find(|slot| {
        let wanted = NSString::from_str(&frame_slot_name(*slot));
        !windows
            .iter()
            .any(|window| window.frameAutosaveName() == wanted)
    })
    // `0..` is infinite and every window holds at most one slot, so a free one always
    // exists long before the range does not.
    .unwrap_or(0)
}

fn frame_slot_name(slot: u32) -> String {
    format!("metalterm-window-{slot}")
}

/// Builds a window, and reports whether it took its geometry from a saved frame.
///
/// `remember` is false for a tab: it takes its parent's geometry, so a saved frame of its
/// own is never applied — but setting the name anyway made every tab claim a slot, write
/// its own defaults key on every drag of the group, and shift the numbering of every
/// window opened after it.
///
/// The caller needs the return: centring an unplaced window is right, and centring one
/// that has just been restored throws the restore away. Measured — the size came back and
/// the origin did not, because `center()` ran unconditionally afterwards.
fn make_window(mtm: MainThreadMarker, frame: NSRect, remember: bool) -> (Retained<NSWindow>, bool) {
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("metalterm"));
    // The 48 pt titlebar keeps native traffic lights while Metal paints its themed fill;
    // the chrome that sits in it arrives at S8.
    window.setTitlebarAppearsTransparent(true);
    window.setTabbingMode(NSWindowTabbingMode::Preferred);
    window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
    window.setMinSize(NSSize::new(400.0, 240.0));
    unsafe { window.setReleasedWhenClosed(false) };

    // Remember where the window was. `setFrameAutosaveName` is the whole of it: AppKit
    // writes the frame to the user's defaults on every move and resize, and applies it on
    // the next `initWithContentRect:`. The rect passed above is therefore only ever the
    // *first* run's geometry.
    //
    // Named per window rather than once for the app, because two windows sharing an
    // autosave name overwrite each other's frame and both end up wherever the last one
    // was dragged.
    let saved = if remember {
        let name = NSString::from_str(&frame_slot_name(next_frame_slot(mtm)));
        window.setFrameAutosaveName(&name) && window.setFrameUsingName(&name)
    } else {
        false
    };
    // Lets macOS reopen the session's windows after a restart, when the user has not
    // asked for windows to be closed on quit.
    window.setRestorable(true);
    (window, saved)
}

pub(crate) fn open_tab(parent: &NSWindow) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(ctx) = context() else { return };
    let renderer = match Renderer::new(ctx, parent.backingScaleFactor()) {
        Ok(renderer) => renderer,
        Err(error) => {
            eprintln!("metalterm: cannot open tab: {error}");
            return;
        }
    };
    let frame = parent.frame();
    // A tab takes its parent's geometry, so it claims no saved-frame slot at all.
    let (window, _restored) = make_window(mtm, frame, false);
    let view = TerminalView::new(mtm, window.contentLayoutRect(), renderer);
    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));
    parent.addTabbedWindow_ordered(&window, NSWindowOrderingMode::Above);
    window.makeKeyAndOrderFront(None);
    view.start_clock();
    view.start_display_link();
    EXTRA_WINDOWS.with_borrow_mut(|windows| windows.push(window));
}

pub(crate) fn release_window(window_number: isize) {
    EXTRA_WINDOWS.with_borrow_mut(|windows| {
        windows.retain(|window| window.windowNumber() != window_number);
    });
}

fn fatal(mtm: MainThreadMarker, title: &str, detail: &str) {
    eprintln!("metalterm: {title}: {detail}");
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Critical);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));
    alert.runModal();
    std::process::exit(1);
}
