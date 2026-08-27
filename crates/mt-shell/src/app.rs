//! Application bootstrap: window, view, and the startup failure path.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationLaunchIsDefaultLaunchKey, NSApplicationLaunchUserNotificationKey,
    NSApplicationTerminateReply, NSMenu, NSScreen, NSWindow, NSWindowButton, NSWindowOrderingMode,
    NSWindowStyleMask, NSWindowTabbingMode, NSWindowTitleVisibility,
};
use objc2_foundation::{
    MainThreadMarker, NSBundle, NSNotification, NSNumber, NSPoint, NSRect, NSSize, NSString,
};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

use crate::view::{TerminalView, guard, guard_with};

/// Default window size. The handoff's prototype frame is 1240×772 (README, "The two
/// surfaces"); in the real app this is just the initial size of a normal resizable
/// macOS window.
const DEFAULT_SIZE: NSSize = NSSize::new(1240.0, 772.0);

define_class!(
    // SAFETY: NSObject imposes no subclassing requirements, and this type has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTAppDelegate"]
    struct AppDelegate;

    // Required of any delegate: `NSApplication` asks whether it responds to each optional
    // method before sending one.
    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        /// Records why LaunchServices started the process. A Service launch is deliberately
        /// not a default launch: `run` uses this bit to avoid creating a throwaway Home tab
        /// before the request supplies its exact directory.
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn application_did_finish_launching(&self, notification: &NSNotification) {
            guard("applicationDidFinishLaunching:", || {
                let is_default = launch_notification_bool(
                    notification,
                    unsafe { NSApplicationLaunchIsDefaultLaunchKey },
                )
                .unwrap_or(true);
                let from_notification = launch_notification_has_key(
                    notification,
                    unsafe { NSApplicationLaunchUserNotificationKey },
                );
                LAUNCH_CONTEXT.set(Some(LaunchContext {
                    is_default,
                    from_notification,
                }));
            });
        }

        /// Ghostty's behaviour, and the owner's call: closing the last window ends the
        /// process, rather than leaving the macOS convention's menu bar over nothing.
        ///
        /// Measured rather than assumed (`examples/last_window_probe.rs`): AppKit asks this
        /// only when no *visible* window is left, so an open settings window keeps the app
        /// alive, and a window held by `EXTRA_WINDOWS` past its close — `releasedWhenClosed`
        /// is false for every window here — does not count as still open.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _app: &NSApplication) -> bool {
            // Wrapped for completeness (#59) rather than because this can fail: it is a
            // constant. `guard`'s `bool::default()` would be `false` — "keep running with
            // no windows" — so the fallback is spelled out instead, matching the answer
            // the body gives.
            guard_with("applicationShouldTerminateAfterLastWindowClosed:", true, || true)
        }

        /// `⌘Q`, Dock Quit, and updater/system termination requests all meet here. A
        /// running foreground command defers termination until the sheet answers; an idle
        /// app keeps AppKit's immediate path.
        #[unsafe(method(applicationShouldTerminate:))]
        fn application_should_terminate(
            &self,
            app: &NSApplication,
        ) -> NSApplicationTerminateReply {
            guard_with(
                "applicationShouldTerminate:",
                NSApplicationTerminateReply::TerminateCancel,
                || crate::close::request_quit(app),
            )
        }

        /// Supplies the contextual menu shown on Metalterm's Dock icon.
        #[unsafe(method_id(applicationDockMenu:))]
        fn application_dock_menu(&self, _app: &NSApplication) -> Option<Retained<NSMenu>> {
            guard_with("applicationDockMenu:", None, || {
                MainThreadMarker::new().map(crate::menu::dock_menu)
            })
        }
    }

    impl AppDelegate {
        /// Opens the ordinary launch window only if no Service request won the first
        /// run-loop turn and created an exact-directory window of its own.
        #[unsafe(method(openInitialWindow))]
        fn open_initial_window(&self) {
            guard("openInitialWindow", || {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                open_initial_window(mtm);
            });
        }

        /// Starts Sparkle's background schedule, off the launch path. See
        /// [`schedule_updater_start`] for why it is not called inline.
        #[unsafe(method(startUpdater))]
        fn start_updater(&self) {
            guard("startUpdater", || {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                crate::updater::start(mtm);
            });
        }
    }
);

/// Arms the updater's background schedule to start once the terminal is on screen.
///
/// `updater::start` reaches `NSBundle::load` for `Sparkle.framework`, and a `dlopen` of a
/// whole framework is not something the first frame should wait behind: measured at ~5 ms,
/// entirely before the window existed. The schedule itself does not care when it begins —
/// only that it begins without the user opening a menu — so it begins after the first
/// frames instead of before the first window.
///
/// The delayed selector is the same mechanism `TerminalView`'s model pump uses. It is
/// registered before `app.run()` and fires once the run loop is turning.
fn schedule_updater_start(mtm: MainThreadMarker) {
    let Some(delegate) = DELEGATE.with_borrow(|slot| slot.clone()) else {
        // No delegate means `install_delegate` has not run; start inline rather than
        // silently dropping the schedule.
        crate::updater::start(mtm);
        return;
    };
    unsafe {
        let _: () = msg_send![
            &*delegate,
            performSelector: sel!(startUpdater),
            withObject: std::ptr::null::<AnyObject>(),
            afterDelay: 1.0f64,
        ];
    }
}

/// Defers the ordinary first window to the first run-loop turn.
///
/// `NSPerformService` launches the provider and delivers its request as the run loop
/// starts. Scheduling rather than constructing the Home window inline lets that request
/// create the one exact-directory window first; this selector then observes it and does
/// nothing. A normal launch pays no timer interval — only one queue turn.
fn schedule_initial_window(mtm: MainThreadMarker) {
    let Some(delegate) = DELEGATE.with_borrow(|slot| slot.clone()) else {
        open_initial_window(mtm);
        return;
    };
    unsafe {
        let _: () = msg_send![
            &*delegate,
            performSelector: sel!(openInitialWindow),
            withObject: std::ptr::null::<AnyObject>(),
            afterDelay: 0.0f64,
        ];
    }
}

thread_local! {
    /// The app delegate. AppKit does not retain a delegate, so this is what keeps it alive
    /// for the life of the process.
    static DELEGATE: RefCell<Option<Retained<AppDelegate>>> = const { RefCell::new(None) };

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

    /// The pane whose ⌘-hover link is lit. There is one pointer, so there is at most one
    /// underline anywhere in the process — and the pane that lit it is not always the pane
    /// that sees ⌘ come back up, because `flagsChanged:` reaches only the keyboard's pane.
    static HOVER_PANE: RefCell<Option<Retained<TerminalView>>> = const { RefCell::new(None) };

    /// Set by `applicationDidFinishLaunching:` before launch policy is evaluated. The
    /// provider may arrive earlier, but it does not read this cell; `Cell` is sufficient
    /// because launch and every AppKit callback are main-thread-only.
    static LAUNCH_CONTEXT: Cell<Option<LaunchContext>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct LaunchContext {
    is_default: bool,
    from_notification: bool,
}

fn launch_notification_bool(notification: &NSNotification, key: &NSString) -> Option<bool> {
    let info = notification.userInfo()?;
    let key: &AnyObject = key;
    info.objectForKey(key)?
        .downcast::<NSNumber>()
        .ok()
        .map(|value| value.boolValue())
}

fn launch_notification_has_key(notification: &NSNotification, key: &NSString) -> bool {
    let Some(info) = notification.userInfo() else {
        return false;
    };
    let key: &AnyObject = key;
    info.objectForKey(key).is_some()
}

/// Whether this launch needs the ordinary first Home window.
///
/// LaunchServices marks a Service launch as non-default. In that case the provider owns
/// creating the first window, with the requested directory. Unbundled development runs,
/// the explicit bring-up harness, and the internal restart keep their historical window.
fn launch_wants_initial_window() -> bool {
    let launch = LAUNCH_CONTEXT.get().unwrap_or(LaunchContext {
        is_default: true,
        from_notification: false,
    });
    launch_needs_initial_window(
        launch,
        has_terminal_window(),
        std::env::var_os("MT_FORCE_ACTIVE").is_some()
            || std::env::var_os("MT_RUN_SECONDS").is_some()
            || std::env::var_os("MT_SETTINGS_WINDOW").is_some()
            || std::env::var_os("MT_SPLITS").is_some(),
        std::env::args_os().any(|arg| arg == "--mt-restart-activate"),
        NSBundle::mainBundle().bundleIdentifier().is_some(),
    )
}

fn launch_needs_initial_window(
    launch: LaunchContext,
    has_terminal: bool,
    bring_up: bool,
    restarting: bool,
    is_bundled: bool,
) -> bool {
    !has_terminal
        && (launch.is_default || launch.from_notification || bring_up || restarting || !is_bundled)
}

/// Adds a view to the broadcast list. Identity is the pointer: `viewDidMoveToWindow` can
/// fire more than once for one view, and two registrations would adopt twice.
pub(crate) fn register_view(view: &TerminalView) {
    LIVE_VIEWS.with_borrow_mut(|views| {
        if !views.iter().any(|existing| std::ptr::eq(&**existing, view)) {
            views.push(view.retain());
        }
    });
    view.set_update_available(crate::updater::update_available());
}

pub(crate) fn unregister_view(view: &TerminalView) {
    LIVE_VIEWS.with_borrow_mut(|views| views.retain(|existing| !std::ptr::eq(&**existing, view)));
    // A pane taken out of its window must not stay retained here by a hover nobody can
    // see any more.
    HOVER_PANE.with_borrow_mut(|slot| {
        if slot.as_deref().is_some_and(|lit| std::ptr::eq(lit, view)) {
            slot.take();
        }
    });
}

/// Records the pane that now owns the ⌘-hover, and hands back the pane that owned it
/// before when that was a different one and still has an underline to put out.
///
/// The old pane is handed back rather than cleared here, for `broadcast_settings`'
/// reason: clearing reaches into a renderer and into AppKit's cursor, and none of that
/// may run while this cell is borrowed.
pub(crate) fn claim_link_hover(pane: Option<&TerminalView>) -> Option<Retained<TerminalView>> {
    HOVER_PANE.with_borrow_mut(|slot| {
        let unchanged = match (slot.as_deref(), pane) {
            (Some(lit), Some(next)) => std::ptr::eq(lit, next),
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            return None;
        }
        let previous = slot.take();
        *slot = pane.map(TerminalView::retain);
        previous
    })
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

/// Starts a replacement app process, then ends this one.
///
/// A shell integration choice such as `Input dock` is installed while a session starts, so
/// a process restart is the only honest way to apply it everywhere. The successor receives an
/// internal activation argument, which brings its window to the front instead of leaving it
/// behind the process that initiated the restart. Spawning succeeds before `terminate:` is
/// sent; a failure therefore leaves this app and its sessions alive.
pub(crate) fn restart(mtm: MainThreadMarker) -> std::io::Result<()> {
    let executable = std::env::current_exe()?;
    std::process::Command::new(executable)
        .arg("--mt-restart-activate")
        .spawn()?;
    crate::close::bypass_next_termination_confirmation();
    NSApplication::sharedApplication(mtm).terminate(None);
    Ok(())
}

/// Tells every open terminal whether Sparkle has found an installable update.
pub(crate) fn broadcast_update_available(available: bool) {
    let views = LIVE_VIEWS.with_borrow(|views| views.clone());
    for view in views {
        view.set_update_available(available);
    }
    crate::settings_ui::repaint_update_available();
}

/// The shared GPU context, built on first use.
///
/// A tab or split that cannot reach this has nothing to draw with, so the error is
/// reported where it happens rather than papered over.
pub(crate) fn context() -> Option<Rc<GpuContext>> {
    try_context().ok()
}

/// The same, keeping the reason.
///
/// `context()` throws the error away because a tab that cannot reach the GPU has nothing to do
/// with it. Start-up does: the reason is the whole diagnosis, and it used to reach the user as
/// the fixed string `no Metal context` through an `eprintln!` that a Finder launch discards —
/// which is how a shader library stamped for macOS 26 shipped twice with nobody able to say why
/// the app would not open. Every failure now names its stage and lands in
/// `~/Library/Logs/Metalterm/`.
pub(crate) fn try_context() -> Result<Rc<GpuContext>, mt_gpu::GpuError> {
    CONTEXT.with_borrow_mut(|slot| {
        if let Some(ctx) = slot {
            return Ok(Rc::clone(ctx));
        }
        match GpuContext::new(DRAWABLE_FORMAT) {
            Ok(ctx) => {
                *slot = Some(Rc::clone(&ctx));
                Ok(ctx)
            }
            Err(error) => {
                crate::diag::log(format_args!("gpu: {} failed: {error}", error.stage()));
                Err(error)
            }
        }
    })
}

/// The shared GPU context **only if something has already built it**.
///
/// For a reader that wants to report on the context rather than draw with one:
/// `THIS MACHINE`'s rows would otherwise create a device, a queue, a shader library and
/// every pipeline as a side effect of opening the settings window on a build where
/// nothing else had.
pub(crate) fn context_if_built() -> Option<Rc<GpuContext>> {
    CONTEXT.with_borrow(|slot| slot.as_ref().map(Rc::clone))
}

/// Runs the application. Returns only when the user quits.
pub fn run() {
    // First thing, before any window exists: a failure during start-up is exactly the one
    // a tester cannot report, because nothing is on screen yet to report it from.
    crate::diag::init();
    // The app is the process that *should* read the user's `shell.*`; a test binary is not,
    // and `mt-core` defaults to reading no file so that it cannot be. `R9e-07`.
    mt_core::set_shell_settings(mt_core::ShellSettings::UserConfig);
    let mtm = MainThreadMarker::new().expect("mt-shell::run must be called on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    install_delegate(mtm, &app);
    // Before the first window: a chord that is not in the menu when a window which is not
    // a terminal becomes key is a chord that does nothing at all.
    crate::menu::install(mtm, &app);
    // Armed here, run later: the schedule has to exist without the user opening a menu,
    // but `dlopen`-ing Sparkle is not something the first window should wait behind.
    schedule_updater_start(mtm);

    // Startup failures are reported and exit non-zero; they never panic (spec §6).
    match try_context() {
        Ok(_) => {}
        Err(error) => {
            // `try_context` has already named the stage and the error. What start-up adds is the
            // environment, and it goes to the log rather than the alert: it is what a bug report
            // needs and what nobody can be asked to retype. `device_report` runs only on the way
            // out, so a healthy launch never pays for the second device enumeration.
            crate::diag::log(format_args!("gpu: {}", mt_gpu::device_report()));
            crate::diag::log(format_args!(
                "gpu: shader library {}",
                mt_gpu::metallib_path().display()
            ));
            crate::diag::log(format_args!("host: {}", crate::diag::host_report()));
            // Redacted for the alert, whole in the log above. `MetallibMissing` carries
            // `env!("MT_METALLIB")` — the *build machine's* absolute path, baked into every
            // release binary — and a dialog on someone else's Mac is no place for it.
            fatal(
                mtm,
                "Metalterm cannot start",
                &format!(
                    "{} failed.\n\n{}\n\nDetails were written to \
                     ~/Library/Logs/Metalterm/metalterm.log",
                    error.stage(),
                    crate::diag::redact_for_display(&error.to_string())
                ),
            );
            return;
        }
    }
    // Register only after the GPU is ready, but before `finishLaunching`: pbs may deliver
    // the pending Service during launch completion, and the exact-directory window should
    // win before the ordinary bootstrap is queued. Calling `finishLaunching` explicitly
    // also gives the delegate the documented launch-reason bit; `run` does not finish twice.
    crate::services::install(mtm, &app);
    app.finishLaunching();

    if launch_wants_initial_window() {
        schedule_initial_window(mtm);
    }
    app.run();
}

/// Builds the ordinary first window after the run loop has offered a pending Service
/// request the chance to create its exact-directory window first.
fn open_initial_window(mtm: MainThreadMarker) {
    if has_terminal_window() {
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |s| s.backingScaleFactor());
    let Some(ctx) = context() else { return };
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
    let activate_after_restart = std::env::args_os().any(|arg| arg == "--mt-restart-activate");
    if std::env::var_os("MT_FORCE_ACTIVE").is_some() || activate_after_restart {
        // Test bring-ups and a replacement after Input dock changes both need to come to the
        // front. An occluded test window is throttled, and an occluded replacement looks lost.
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
    // same reason `MT_INPUT` exists: the window is otherwise reachable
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
        // And where it is, in screen points with the origin at the top-left, which is the
        // corner a screen recording is indexed from. A measurement that infers the window
        // from the recording instead has no ground truth to check itself against: locating
        // it by frame variance caught 666x608 px for a 1100x700 pt window, and asking for
        // the top of the ink *inside a box built from the ink* is circular — it answers
        // zero however the viewport behaves.
        let frame = window.frame();
        let screen_h = window
            .screen()
            .map_or(frame.origin.y + frame.size.height, |s| {
                s.frame().size.height
            });
        println!(
            "window-rect {:.0} {:.0} {:.0} {:.0}",
            frame.origin.x,
            screen_h - frame.origin.y - frame.size.height,
            frame.size.width,
            frame.size.height,
        );
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }
}

/// Gives the application the delegate that lets the last window close take the process
/// with it. Kept in a thread-local because `setDelegate:` does not retain.
fn install_delegate(mtm: MainThreadMarker, app: &NSApplication) {
    let delegate = DELEGATE.with_borrow_mut(|slot| {
        slot.get_or_insert_with(|| unsafe { msg_send![AppDelegate::alloc(mtm), init] })
            .clone()
    });
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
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
    (0u32..)
        .find(|slot| {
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

/// Nudges the three native traffic lights to sit centred in the rendered titlebar band
/// instead of where AppKit puts them by default. Measured on a live window
/// (`standardWindowButton:` → `frame()`): each button is 14×14 pt at `x = 9, 32, 55`, `y`
/// 9 pt below the window's top edge — off centre for this app's band, which system
/// defaults are not obliged to match since most titlebars are not this short. Warp's own
/// spacing (screenshot, `S8`) also wants the group 6 pt further from the left edge.
///
/// A one-time reposition after window creation is enough: the group is pinned to the
/// titlebar's top-left corner, which a resize does not move.
fn reposition_traffic_lights(window: &NSWindow) {
    const DX: f64 = 6.0;
    const BUTTON_POINTS: f64 = 14.0;
    const DEFAULT_TOP_OFFSET: f64 = 9.0;
    // `TITLEBAR_POINTS` alone undercounts the rendered band: the chrome draws at
    // `UI_BASE_SCALE` (1.2×) regardless of the user's own zoom, so the rule under the
    // fill sits at `28 * 1.2 = 33.6 pt`, not 28 — confirmed against a live window, pixel
    // row by pixel row, not just this arithmetic. A live `ui_zoom` change is not tracked
    // here; the buttons are positioned once, at window creation.
    let band_points = mt_gpu::grid::TITLEBAR_POINTS * mt_gpu::grid::UI_BASE_SCALE;
    let centred_top_offset = (band_points - BUTTON_POINTS) / 2.0;
    let dy = DEFAULT_TOP_OFFSET - centred_top_offset;
    for kind in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = window.standardWindowButton(kind) {
            let origin = button.frame().origin;
            button.setFrameOrigin(NSPoint::new(origin.x + DX, origin.y + dy));
        }
    }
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
    // `TerminalWindow`, not `NSWindow`: AppKit delivers the tab menu's `Rename Tab…` to the
    // right-clicked tab's *window*, so the window is what has to answer it. See `tabwindow`.
    let window = Retained::into_super(crate::tabwindow::TerminalWindow::new(
        mtm,
        frame,
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView,
    ));
    // The fallback, and only until the first pump: `sync_window_title` takes it over from
    // the focused pane's session within 50 ms of the window existing.
    window.setTitle(&NSString::from_str(crate::view::DEFAULT_TITLE));
    // Hidden, not cleared. The titlebar draws no text — the terminal already says what it
    // is running, and the label was competing with the content for the same strip. But the
    // window keeps its `title`: that string is what the Window menu lists, what a tab wears
    // when there is more than one, what ⌘` and Mission Control show, and what a screen
    // reader announces. Setting it empty would blank all of those instead, leaving a window
    // nothing can name.
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    // The 48 pt titlebar keeps native traffic lights while Metal paints its themed fill;
    // the chrome that sits in it arrives at S8.
    window.setTitlebarAppearsTransparent(true);
    reposition_traffic_lights(&window);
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

enum TabDirectory<'a> {
    Inherit,
    Exact(&'a std::path::Path),
}

pub(crate) fn open_tab(parent: &NSWindow) {
    let _ = open_tab_starting(parent, TabDirectory::Inherit);
}

fn open_tab_starting(parent: &NSWindow, directory: TabDirectory<'_>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(ctx) = context() else { return false };
    let renderer = match Renderer::new(ctx, parent.backingScaleFactor()) {
        Ok(renderer) => renderer,
        Err(error) => {
            eprintln!("metalterm: cannot open tab: {error}");
            return false;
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
    // A new tab opens where the tab it came from is, the same as a new pane does. Read
    // from the parent window's own pane, before this one's shell starts.
    // The first responder, not the content view: in a split window the content view is an
    // `NSSplitView` and the downcast would quietly fail, leaving the new tab in `/` with
    // nothing to show for it.
    match directory {
        TabDirectory::Inherit => {
            let inherited = parent
                .firstResponder()
                .and_then(|responder| responder.downcast::<TerminalView>().ok())
                .or_else(|| {
                    parent
                        .contentView()
                        .and_then(|content| content.downcast::<TerminalView>().ok())
                })
                .and_then(|pane| pane.session_cwd());
            view.start_clock_in(inherited.as_deref().map(std::path::Path::new));
        }
        TabDirectory::Exact(directory) => view.start_clock_at(directory),
    }
    view.start_display_link();
    EXTRA_WINDOWS.with_borrow_mut(|windows| windows.push(window));
    true
}

/// The window a menu-driven "New Tab" should join.
///
/// The key/main window is not enough by itself: opening Settings makes *it* main, and a
/// terminal tab has no business joining the settings window's (nonexistent) tab group.
/// The main window counts only when it is itself a terminal; otherwise this falls back to
/// any still-registered terminal view, which is what makes `⌘T` keep working from the menu
/// once Settings has taken main-window status.
fn tab_parent_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let app = NSApplication::sharedApplication(mtm);
    if let Some(main) = app.mainWindow()
        && LIVE_VIEWS.with_borrow(|views| {
            views.iter().any(|view| {
                view.window()
                    .is_some_and(|window| std::ptr::eq(&*window, &*main))
            })
        })
    {
        return Some(main);
    }
    LIVE_VIEWS.with_borrow(|views| views.iter().find_map(|view| view.window()))
}

/// `⌘T` and the New Tab menu item share this: unlike the view's own `keyDown:` copy, the
/// menu item has no `self.window()` to start from, so it has to find one.
pub(crate) fn open_tab_in_frontmost(mtm: MainThreadMarker) {
    if let Some(parent) = tab_parent_window(mtm) {
        open_tab(&parent);
    }
}

/// Whether a terminal window exists to receive a new tab. Backs the New Tab menu item's
/// enabled state: with every terminal window closed there is nothing for a tab to join,
/// and a menu item that does nothing when clicked should be gray, not just quiet.
pub(crate) fn has_terminal_window() -> bool {
    LIVE_VIEWS.with_borrow(|views| !views.is_empty())
}

/// Opens an independent terminal window: the menu's `⌘N` and New Window item.
///
/// Mirrors what `run` builds for the very first window — same factory, same view
/// construction, same placement — but reports a Metal failure instead of exiting: once the
/// app is already running, one window failing to open is not a reason to take the rest of
/// it down. Works with zero windows on screen, since nothing here reads an existing window.
pub(crate) fn open_window(mtm: MainThreadMarker) {
    let _ = open_window_starting(mtm, None);
}

fn open_window_starting(
    mtm: MainThreadMarker,
    directory: Option<&std::path::Path>,
) -> Option<Retained<NSWindow>> {
    let ctx = context()?;
    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |s| s.backingScaleFactor());
    let renderer = match Renderer::new(ctx, scale) {
        Ok(renderer) => renderer,
        Err(error) => {
            eprintln!("metalterm: cannot open window: {error}");
            return None;
        }
    };
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), DEFAULT_SIZE);
    let (window, restored) = make_window(mtm, frame, true);
    let view = TerminalView::new(mtm, frame, renderer);
    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));
    if !restored {
        window.center();
    }
    // `make_window` leaves every window in `.preferred` tabbing mode, which is right for a
    // window `open_tab` is about to fold into a group deliberately, but wrong for this one:
    // shown as-is, AppKit auto-merges it into whatever other `metalterm-terminal` window is
    // already on screen, turning "New Window" into a second tab of it instead of a window
    // of its own — reproduced by hand, this is not a hypothetical. Disallowing tabbing for
    // the show and restoring `.preferred` right after opts this one presentation out of the
    // automatic merge without leaving the window unable to receive a tab afterward.
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    window.makeKeyAndOrderFront(None);
    window.setTabbingMode(NSWindowTabbingMode::Preferred);
    if let Some(directory) = directory {
        view.start_clock_at(directory);
    } else {
        view.start_clock();
    }
    view.start_display_link();
    // Same reasoning as `open_tab`: AppKit's own retain of an on-screen window is not
    // something this code wants to depend on to keep it alive across the FFI boundary.
    EXTRA_WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
    Some(window)
}

/// Opens every directory from one Finder Service request.
///
/// With an existing terminal, every destination joins its native tab group. On a cold
/// Service launch there is deliberately no bootstrap window, so the first destination
/// becomes a window and the remainder become tabs in it. The explicit path route bypasses
/// the ordinary new-tab working-directory policy.
pub(crate) fn open_service_tabs(mtm: MainThreadMarker, directories: &[std::path::PathBuf]) -> bool {
    let app = NSApplication::sharedApplication(mtm);
    let mut parent = tab_parent_window(mtm);
    let mut opened = false;
    for directory in directories {
        let success = if let Some(parent) = parent.as_deref() {
            open_tab_starting(parent, TabDirectory::Exact(directory))
        } else if let Some(window) = open_window_starting(mtm, Some(directory)) {
            parent = Some(window);
            true
        } else {
            false
        };
        if !success {
            if opened {
                app.activate();
            }
            return false;
        }
        opened = true;
    }
    if opened {
        app.activate();
    }
    opened
}

/// Opens every directory from one Finder Service request in its own native window.
///
/// This deliberately uses the same independent-window path as ⌘N, including AppKit's
/// automatic-tab opt-out, while preserving the exact directory supplied by Finder.
pub(crate) fn open_service_windows(
    mtm: MainThreadMarker,
    directories: &[std::path::PathBuf],
) -> bool {
    let app = NSApplication::sharedApplication(mtm);
    let mut opened = false;
    for directory in directories {
        if open_window_starting(mtm, Some(directory)).is_none() {
            if opened {
                app.activate();
            }
            return false;
        }
        opened = true;
    }
    if opened {
        app.activate();
    }
    opened
}

/// `⌥⇧⌘W` — Close All Windows. Every window this app has on screen, tabs included.
///
/// Which, with `applicationShouldTerminateAfterLastWindowClosed:` above returning true, is
/// Quit by another name. That is what it is in Ghostty too, and it is not a reason to keep
/// the item out: it is the one command that ends a session spread over several windows
/// without hunting each one down.
///
/// The list is copied out first — closing a window takes it out of `windows()` — and only
/// closable ones are asked, because `performClose:` on a window with no close button beeps
/// instead, and `windows()` holds AppKit's own panels as well as this app's.
pub(crate) fn close_all_windows(mtm: MainThreadMarker) {
    crate::close::request_all_windows(mtm);
}

pub(crate) fn closable_windows(mtm: MainThreadMarker) -> Vec<Retained<NSWindow>> {
    let mut windows: Vec<Retained<NSWindow>> = Vec::new();
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        if !window.isVisible() || !window.styleMask().contains(NSWindowStyleMask::Closable) {
            continue;
        }
        // A tab group is one visible on-screen window, but every tab is an NSWindow that
        // must be closed. Expand from the visible member and deduplicate because AppKit's
        // application list may also enumerate the other members directly.
        let grouped: Vec<Retained<NSWindow>> = window
            .tabGroup()
            .map(|group| group.windows().iter().collect())
            .unwrap_or_else(|| vec![window.retain()]);
        for candidate in grouped {
            if candidate.styleMask().contains(NSWindowStyleMask::Closable)
                && !windows
                    .iter()
                    .any(|existing| std::ptr::eq(&**existing, &*candidate))
            {
                windows.push(candidate);
            }
        }
    }
    windows
}

fn close_sheet_anchor(window: Retained<NSWindow>) -> Retained<NSWindow> {
    window
        .tabGroup()
        .and_then(|group| group.selectedWindow())
        .unwrap_or(window)
}

/// First reason the requested close needs confirmation, and a window for its sheet.
///
/// `None` for `windows` means the whole application. A grouped-window close passes its
/// tab count: under the default policy that is enough to warn, matching native-terminal
/// behaviour, and avoids every PTY syscall. Other scopes sample at most one syscall per
/// pane and stop on the first risk.
pub(crate) fn first_close_trigger(
    windows: Option<&[Retained<NSWindow>]>,
    multiple_tabs: usize,
) -> Option<(Retained<NSWindow>, crate::close::Trigger)> {
    LIVE_VIEWS.with_borrow(|views| {
        for view in views {
            let Some(window) = view.window() else {
                continue;
            };
            if windows.is_some_and(|wanted| {
                !wanted
                    .iter()
                    .any(|candidate| std::ptr::eq(&**candidate, &*window))
            }) {
                continue;
            }
            let Some(mode) = view.confirm_close_mode() else {
                return Some((
                    close_sheet_anchor(window),
                    crate::close::Trigger::Process(mt_core::CloseRisk::UnknownAlive),
                ));
            };
            match mode {
                mt_core::settings::ConfirmCloseMode::Never => continue,
                mt_core::settings::ConfirmCloseMode::Always => {
                    return Some((close_sheet_anchor(window), crate::close::Trigger::Always));
                }
                mt_core::settings::ConfirmCloseMode::Running if multiple_tabs > 1 => {
                    return Some((
                        close_sheet_anchor(window),
                        crate::close::Trigger::MultipleTabs(multiple_tabs),
                    ));
                }
                mt_core::settings::ConfirmCloseMode::Running => {}
            }
            let risk = view.close_risk();
            if risk != mt_core::CloseRisk::Safe {
                return Some((
                    close_sheet_anchor(window),
                    crate::close::Trigger::Process(risk),
                ));
            }
        }
        None
    })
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

#[cfg(test)]
mod tests {
    use super::{LaunchContext, launch_needs_initial_window};

    #[test]
    fn a_cold_service_launch_waits_for_its_exact_directory() {
        let service = LaunchContext {
            is_default: false,
            from_notification: false,
        };
        assert!(!launch_needs_initial_window(
            service, false, false, false, true
        ));
        assert!(
            !launch_needs_initial_window(service, true, false, false, true),
            "a provider that already opened its window must never get a second one"
        );
    }

    #[test]
    fn ordinary_direct_notification_and_restart_launches_keep_a_window() {
        let ordinary = LaunchContext {
            is_default: true,
            from_notification: false,
        };
        let external = LaunchContext {
            is_default: false,
            from_notification: false,
        };
        let notification = LaunchContext {
            is_default: false,
            from_notification: true,
        };
        assert!(launch_needs_initial_window(
            ordinary, false, false, false, true
        ));
        assert!(launch_needs_initial_window(
            external, false, true, false, true
        ));
        assert!(launch_needs_initial_window(
            external, false, false, false, false
        ));
        assert!(launch_needs_initial_window(
            notification,
            false,
            false,
            false,
            true
        ));
        assert!(launch_needs_initial_window(
            external, false, false, true, true
        ));
    }
}
