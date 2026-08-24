//! Offscreen probe: does a real shell closing its terminal actually close it — for a shell
//! that typed `exit` and for one that was killed outright, which the owner asked to treat
//! the same way?
//!
//! W2-24's unit tests cover the decision; this covers the wiring around it — a real
//! `Session`, a real `zsh`, the model pump that notices the child go, the deferred close,
//! and `NSWindow` really closing. `MT_INPUT` is the app's own bring-up hook: `start_session`
//! writes it to the child, so nothing is typed into anything.
//!
//! Throwaway, and the same shape as `divider_probe`: `Prohibited` activation policy and no
//! window ever ordered front, so nothing appears on screen and nothing steals focus. The
//! close is observed through `NSWindowWillCloseNotification` because an offscreen window is
//! not `visible` before the close either.
//!
//! Run: `cargo run -p mt-shell --example exit_close_probe`

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSRunLoop,
    NSSize, NSString,
};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
use mt_shell::view::TerminalView;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTCloseWatcher"]
    #[ivars = Cell<bool>]
    struct CloseWatcher;

    impl CloseWatcher {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            self.ivars().set(true);
        }
    }
);

fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

/// Runs one shell to its death and reports whether the window closed. `settle` is how long
/// to keep pumping once the child is expected to be gone — long enough for a close that
/// was going to happen to have happened.
fn run_case(
    mtm: MainThreadMarker,
    ctx: std::rc::Rc<GpuContext>,
    input: &str,
    settle: f64,
) -> (bool, bool) {
    // Read by `Renderer::start_session`, which writes it to the child the moment the
    // session comes up. `\n` becomes a carriage return there.
    //
    // SAFETY: single-threaded, and read only by the `start_clock` below.
    unsafe { std::env::set_var("MT_INPUT", input) };

    let renderer = Renderer::new(ctx, 2.0).expect("no renderer");
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 600.0));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };

    let watcher = CloseWatcher::alloc(mtm).set_ivars(Cell::new(false));
    let watcher: Retained<CloseWatcher> = unsafe { msg_send![super(watcher), init] };
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &watcher,
            sel!(windowWillClose:),
            Some(&NSString::from_str("NSWindowWillCloseNotification")),
            Some(&window),
        );
    };

    let view = TerminalView::new(mtm, frame, renderer);
    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));
    // No display link and no `orderFront`: the model pump alone drives this, which is the
    // path an occluded or offscreen terminal runs on anyway.
    view.start_clock();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline && !watcher.ivars().get() {
        pump(0.05);
    }
    pump(settle);
    let closed = watcher.ivars().get();
    if !closed {
        window.close();
    }
    (closed, window.isVisible())
}

/// What that same input does to a bare `Session`, with no view around it. Without this the
/// "did not close" below could just as well be a shell that never died.
fn status_of(input: &str) -> Option<mt_core::ChildExit> {
    let mut session = mt_core::Session::spawn(mt_core::WinSize {
        cols: 80,
        rows: 24,
        width_px: 800,
        height_px: 480,
    })
    .expect("could not spawn a session");
    session.write(input.replace("\\n", "\r").as_bytes());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        session.pump(0);
        if session.child_exited && session.child_exit().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    session.child_exit()
}

fn main() {
    // `R3e-04`. A second entry point that opens panes: it is not `mt_shell::run`, so it must
    // say which settings source its spawns read. The probe's subject is the window closing,
    // not the user's config, so it declares the defaults — and declaring them is what makes
    // it a choice rather than the silent state a spawn falls into.
    mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let (closed, visible) = run_case(mtm, std::rc::Rc::clone(&ctx), "exit\\n", 0.5);
    println!(
        "`exit`: {:?} · window closed {closed} · still visible {visible} (want closed true)",
        status_of("exit\\n")
    );

    // Death by a signal closes the terminal too — "yes, do it like Ghostty." `$$` is the
    // shell's own pid, so this is a `SIGKILL` nobody could have caught.
    let (closed, visible) = run_case(mtm, ctx, "kill -9 $$\\n", 0.5);
    println!(
        "`kill -9 $$`: {:?} · window closed {closed} · still visible {visible} \
         (want closed true)",
        status_of("kill -9 $$\\n")
    );
}
