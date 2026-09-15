//! Application bootstrap: window, view, and the startup failure path.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{ClassType, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationDidFinishRestoringWindowsNotification, NSApplicationLaunchIsDefaultLaunchKey,
    NSApplicationLaunchUserNotificationKey, NSApplicationTerminateReply, NSMenu, NSScreen,
    NSSplitView, NSUserInterfaceItemIdentification, NSView, NSWindow, NSWindowRestoration,
    NSWindowStyleMask, NSWindowTabbingMode, NSWindowTitleVisibility,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSBundle, NSCoder, NSDictionary, NSError, NSNotification,
    NSNotificationCenter, NSNumber, NSPoint, NSRect, NSSize, NSString, NSURL, NSUserDefaults,
};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

use crate::split::PaneSplitView;
use crate::view::{TerminalView, guard, guard_with};
use crate::window_restore::{LayoutNode, WindowArchive};

/// Default window size. The handoff's prototype frame is 1240×772 (README, "The two
/// surfaces"); in the real app this is just the initial size of a normal resizable
/// macOS window.
const DEFAULT_SIZE: NSSize = NSSize::new(1240.0, 772.0);
const APPLE_PRESS_AND_HOLD_ENABLED: &str = "ApplePressAndHoldEnabled";

static TAB_TRACE_ENABLED: OnceLock<bool> = OnceLock::new();
static TAB_GATE_AUTORUN_COUNT: OnceLock<Option<usize>> = OnceLock::new();

fn terminal_keyboard_defaults() -> Retained<NSDictionary<NSString, AnyObject>> {
    let press_and_hold = NSString::from_str(APPLE_PRESS_AND_HOLD_ENABLED);
    let disabled = NSNumber::new_bool(false);
    NSDictionary::from_slices(&[&*press_and_hold], &[&disabled as &AnyObject])
}

fn register_terminal_keyboard_defaults() {
    let defaults = terminal_keyboard_defaults();
    // SAFETY: the dictionary has the documented NSString key and NSNumber value.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

#[derive(Clone, Copy)]
struct TabOpenTrace {
    started: Instant,
    previous: Instant,
}

impl TabOpenTrace {
    fn begin() -> Option<Self> {
        if !*TAB_TRACE_ENABLED.get_or_init(|| std::env::var_os("MT_TAB_TRACE").is_some()) {
            return None;
        }
        let now = Instant::now();
        eprintln!(
            "mt-tab-open: {:>8.3} ms (+{:>7.3}) request received",
            0.0, 0.0
        );
        Some(Self {
            started: now,
            previous: now,
        })
    }

    fn mark(&mut self, label: &str) {
        let now = Instant::now();
        eprintln!(
            "mt-tab-open: {:>8.3} ms (+{:>7.3}) {label}",
            now.duration_since(self.started).as_secs_f64() * 1_000.0,
            now.duration_since(self.previous).as_secs_f64() * 1_000.0,
        );
        self.previous = now;
    }
}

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
                maybe_schedule_initial_window();
            });
        }

        /// Makes the no-focus probe fail if AppKit activates this process even briefly.
        /// Point-in-time checks below cover the expected steady state; the delegate callback
        /// also catches a transient activation between those checks.
        #[unsafe(method(applicationDidBecomeActive:))]
        fn application_did_become_active(&self, _notification: &NSNotification) {
            guard("applicationDidBecomeActive:", || {
                if no_focus_automation() {
                    eprintln!("mt-no-focus: FAIL application became active");
                }
            });
        }

        /// Handles an event-only deep link from another application. There is no socket,
        /// listener, timer, or registry: Launch Services delivers the request and the cold
        /// path scans only the live AppKit windows once.
        #[unsafe(method(application:openURLs:))]
        fn application_open_urls(&self, app: &NSApplication, urls: &NSArray<NSURL>) {
            guard("application:openURLs:", || {
                handle_open_urls(app, urls);
            });
        }

        /// Requests secure decoding for AppKit's archive and Metalterm's bounded `NSData`
        /// payload. The custom payload contains no Objective-C object graph of its own.
        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn application_supports_secure_restorable_state(&self, _app: &NSApplication) -> bool {
            guard_with("applicationSupportsSecureRestorableState:", true, || true)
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
                || {
                    // Snapshot content changes continuously, but invalidating on every PTY
                    // batch would tax the hot path. One cold invalidation at the actual
                    // termination boundary gives AppKit the latest pixels for ordinary,
                    // system, and updater quits.
                    invalidate_restoration_for_update_relaunch();
                    crate::close::request_quit(app)
                },
            )
        }

        #[cfg(feature = "agent-bridge")]
        #[unsafe(method(applicationWillTerminate:))]
        fn application_will_terminate(&self, _notification: &NSNotification) {
            guard("applicationWillTerminate:", crate::agent_bridge::cleanup_socket);
        }

        /// Supplies the contextual menu shown on Metalterm's Dock icon.
        #[unsafe(method_id(applicationDockMenu:))]
        fn application_dock_menu(&self, _app: &NSApplication) -> Option<Retained<NSMenu>> {
            guard_with("applicationDockMenu:", None, || {
                MainThreadMarker::new().map(crate::menu::dock_menu)
            })
        }
    }

    unsafe impl NSWindowRestoration for AppDelegate {
        /// Recreates one terminal container for AppKit, then lets AppKit apply the decoded
        /// frame, ordering, and Space. The PTY is deliberately a fresh shell.
        #[unsafe(method(restoreWindowWithIdentifier:state:completionHandler:))]
        unsafe fn restore_window(
            identifier: &NSString,
            state: &NSCoder,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSWindow, *mut NSError)>,
        ) {
            let restored = guard_with("restoreWindowWithIdentifier:state:completionHandler:", None, || {
                if !RESTORATION_ENABLED.get() {
                    return None;
                }
                restore_terminal_window(identifier, state)
            });
            let window_ptr = restored
                .as_ref()
                .map_or(std::ptr::null_mut(), |restored| {
                    Retained::as_ptr(&restored.window) as *mut NSWindow
                });
            completion_handler.call((window_ptr, std::ptr::null_mut()));
            if let Some(restored) = restored {
                schedule_restored_terminal(restored);
            }
            // Normally gated by the finish-restoring notification. This also covers an
            // old archive rejected while the setting is off, when no observer is installed.
            maybe_schedule_initial_window();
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

        /// Gives an ambiguous non-default launch one complete run-loop turn for a Finder
        /// Service request to create its exact-directory terminal. If there was no Service
        /// (for example because AppKit rejected a damaged saved-state entry before reaching
        /// our restoration class), the ordinary guarded bootstrap runs on the turn after it.
        #[unsafe(method(deferInitialWindowForService))]
        fn defer_initial_window_for_service(&self) {
            guard("deferInitialWindowForService", || {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                schedule_initial_window(mtm);
            });
        }

        /// Completes the first half of the launch gate. AppKit posts this even when there
        /// was no archive, so a normal opt-in launch cannot get stuck without a window.
        #[unsafe(method(applicationDidFinishRestoringWindows:))]
        fn application_did_finish_restoring_windows(&self, _notification: &NSNotification) {
            guard("applicationDidFinishRestoringWindows:", || {
                // This notification is posted once per launch. Drop the registration as
                // soon as it has served the gate, so even an enabled run carries no
                // persistent observer entry after startup.
                unsafe {
                    NSNotificationCenter::defaultCenter().removeObserver_name_object(
                        self.as_ref(),
                        Some(NSApplicationDidFinishRestoringWindowsNotification),
                        None,
                    );
                }
                RESTORATION_FINISHED.set(true);
                maybe_schedule_initial_window();
            });
        }

        /// Starts the restored window only after AppKit has applied its saved screen and
        /// frame, so its first PTY is born with the real geometry too.
        #[unsafe(method(startRestoredDisplayLink:))]
        fn start_restored_display_link(&self, view: &TerminalView) {
            guard("startRestoredDisplayLink:", || start_restored_view(view));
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

        /// Opens the next tab requested by the opt-in latency harness. The timer runs on
        /// AppKit's main loop, so the measured call is the same `open_tab` implementation
        /// as Command-T without making another application surrender keyboard focus.
        #[unsafe(method(openNextTabForGate))]
        fn open_next_tab_for_gate(&self) {
            guard("openNextTabForGate", || run_next_tab_for_gate(self));
        }
    }
);

fn tab_id_from_open_url(value: &NSString) -> Option<crate::tab_model::TabId> {
    // Reject adversarial/accidental oversized Apple Events before copying their NSString
    // into a Rust allocation on the main thread. Canonical links are ASCII, so UTF-16
    // length must match byte length exactly before the strict byte parser runs.
    if value.length() != crate::tab_model::TAB_DEEP_LINK_LEN {
        return None;
    }
    crate::tab_model::TabId::from_deep_link(&value.to_string())
}

/// Focuses one exact live identity across all terminal windows. This is deliberately O(W)
/// only on an external open event; normal rendering, input, title and tab paths pay zero.
fn focus_live_tab(app: &NSApplication, id: crate::tab_model::TabId) -> bool {
    // `Rename Tab…` uses `NSAlert::runModal`, which owns a nested application run loop
    // rather than an attached sheet. Never move the key window or responder underneath it.
    if !deep_link_request_available(app.modalWindow().is_some()) {
        return false;
    }
    for window in app.windows() {
        // A retained-but-closed window must never be resurrected by a stale URL. Likewise,
        // do not disturb responder state underneath an attached confirmation/rename sheet;
        // the caller can retry after modal UI completes.
        if !deep_link_target_available(
            live_terminal_window(&window),
            window.attachedSheet().is_some(),
        ) {
            continue;
        }
        if !crate::window_background::select_tab_id(&window, id) {
            continue;
        }
        app.unhide(None);
        if window.isMiniaturized() {
            window.deminiaturize(None);
        }
        window.makeKeyAndOrderFront(None);
        app.activate();
        return true;
    }
    false
}

const fn deep_link_request_available(has_application_modal: bool) -> bool {
    !has_application_modal
}

const fn deep_link_target_available(is_live_terminal: bool, has_sheet: bool) -> bool {
    is_live_terminal && !has_sheet
}

/// App hiding orders its windows offscreen, so `NSWindow::isVisible` cannot distinguish a
/// hidden live terminal from a retained window that already closed. The live-pane registry
/// has exactly that lifecycle: every pane registers after joining a window and unregisters
/// from `windowWillClose:` before a retained closed window can receive another URL.
pub(crate) fn live_terminal_window(window: &NSWindow) -> bool {
    LIVE_VIEWS.with_borrow(|views| {
        views.iter().any(|view| {
            view.window()
                .is_some_and(|owner| std::ptr::eq(&*owner, window))
        })
    })
}

/// Applies one Launch Services batch in order and stops at the first live target. Invalid
/// and stale URLs are deliberately skipped, never reinterpreted as a mutable tab index.
fn handle_open_urls(app: &NSApplication, urls: &NSArray<NSURL>) -> bool {
    for url in urls.iter() {
        let Some(value) = url.absoluteString() else {
            continue;
        };
        let Some(id) = tab_id_from_open_url(&value) else {
            continue;
        };
        if focus_live_tab(app, id) {
            return true;
        }
    }
    false
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn focus_tab_deep_link_for_probe(app: &NSApplication, value: &str) -> bool {
    crate::tab_model::TabId::from_deep_link(value).is_some_and(|id| focus_live_tab(app, id))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn deliver_open_urls_for_probe(app: &NSApplication, values: &[&str]) -> bool {
    let urls = values
        .iter()
        .filter_map(|value| NSURL::URLWithString(&NSString::from_str(value)))
        .collect::<Vec<_>>();
    handle_open_urls(app, &NSArray::from_retained_slice(&urls))
}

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
    if crate::updater::disabled_for_performance_harness() {
        return;
    }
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

/// Adds one extra run-loop boundary only for a launch AppKit reports as non-default without
/// naming why. Finder Services are delivered as the first turn begins; an unrecognized saved
/// archive has nothing to deliver and therefore falls through to one normal Home window.
fn schedule_initial_window_after_service_turn(mtm: MainThreadMarker) {
    let Some(delegate) = DELEGATE.with_borrow(|slot| slot.clone()) else {
        schedule_initial_window(mtm);
        return;
    };
    unsafe {
        let _: () = msg_send![
            &*delegate,
            performSelector: sel!(deferInitialWindowForService),
            withObject: std::ptr::null::<AnyObject>(),
            afterDelay: 0.0f64,
        ];
    }
}

thread_local! {
    /// The app delegate. AppKit does not retain a delegate, so this is what keeps it alive
    /// for the life of the process.
    static DELEGATE: RefCell<Option<Retained<AppDelegate>>> = const { RefCell::new(None) };

    /// Tabs still to open for `MT_TAB_GATE_AUTORUN`. Main-thread-only diagnostic state;
    /// keeping it here avoids adding even one byte to every production window or pane.
    static TAB_GATE_AUTORUN_REMAINING: Cell<usize> = const { Cell::new(0) };
    static TAB_GATE_AUTORUN_STARTED: Cell<bool> = const { Cell::new(false) };

    /// Explicit Rust owners keep independent terminal-window lifetime unambiguous across
    /// the FFI boundary.
    static EXTRA_WINDOWS: RefCell<Vec<Retained<NSWindow>>> = const { RefCell::new(Vec::new()) };

    /// Working directories waiting for the next-turn restored-pane start. Entries exist
    /// only between AppKit's restoration callback and `startRestoredDisplayLink:`; using a
    /// launch-only side table avoids adding storage or a branch to every live pane.
    static RESTORED_CWDS: RefCell<Vec<(usize, std::path::PathBuf)>> = const { RefCell::new(Vec::new()) };

    /// Divider objects and the optional maximized leaf waiting for the focused restored
    /// pane's next-turn start. Applying them then means AppKit has already installed the
    /// archived frame/screen, so nested ratios are measured against final geometry.
    static RESTORED_LAYOUTS: RefCell<Vec<(usize, RestoredLayout)>> = const { RefCell::new(Vec::new()) };

    /// One-shot authority for each delayed restored-pane start. Teardown removes the
    /// token, so an AppKit-retained selector cannot spawn after its pane has closed.
    static RESTORED_STARTS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };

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
    ///
    /// Window plus stable custom-tab identity is load-bearing. Every hidden tab's 20 Hz
    /// model pump keeps running. A hidden tab can therefore ask to clear *its* hover;
    /// without both owner identities that request clears the selected tab's hover instead,
    /// producing a 20 Hz underline/cursor flicker.
    static HOVER_PANE: RefCell<Option<HoverOwner>> = const { RefCell::new(None) };

    /// Set by `applicationDidFinishLaunching:` before launch policy is evaluated. The
    /// provider may arrive earlier, but it does not read this cell; `Cell` is sufficient
    /// because launch and every AppKit callback are main-thread-only.
    static LAUNCH_CONTEXT: Cell<Option<LaunchContext>> = const { Cell::new(None) };

    /// A process started for normal bundled use may participate in state restoration.
    /// Internal restarts, unbundled runs, and every `MT_*` bring-up stay outside it.
    static RESTORATION_SESSION_ALLOWED: Cell<bool> = const { Cell::new(false) };

    /// Hot-path answer for the restoration class. When false its callback performs no
    /// settings read, string conversion, window construction, or allocation.
    static RESTORATION_ENABLED: Cell<bool> = const { Cell::new(false) };

    /// The first half of the two-phase bootstrap gate. AppKit may post its notification
    /// before or after `applicationDidFinishLaunching:`.
    static RESTORATION_FINISHED: Cell<bool> = const { Cell::new(true) };

    /// Both halves of the gate can call the scheduler. This makes the enqueue exactly once.
    static INITIAL_WINDOW_SCHEDULED: Cell<bool> = const { Cell::new(false) };

    /// Debug-only observability for integration tests that exercise mutation wiring.
    /// This is compiled out of release builds, so invalidation keeps its two-boolean cost.
    #[cfg(debug_assertions)]
    static RESTORATION_INVALIDATIONS: Cell<usize> = const { Cell::new(0) };

    /// Bring-up-only process-entry timestamp for `MT_STARTUP_TRACE=1`.
    static STARTUP_STARTED: Cell<Option<Instant>> = const { Cell::new(None) };

    /// Previous trace marker, so each line reports both cumulative and stage time.
    static STARTUP_LAST: Cell<Option<Instant>> = const { Cell::new(None) };

    /// A display link can submit many frames; the startup trace needs exactly the first.
    static STARTUP_FIRST_FRAME_REPORTED: Cell<bool> = const { Cell::new(false) };

    /// The first submitted frame backed by actual PTY output, rather than the themed shell.
    static STARTUP_FIRST_CONTENT_REPORTED: Cell<bool> = const { Cell::new(false) };

    /// The first submitted frame after the shell integration reached its prompt boundary.
    static STARTUP_FIRST_PROMPT_REPORTED: Cell<bool> = const { Cell::new(false) };
}

fn startup_trace_begin() {
    if std::env::var_os("MT_STARTUP_TRACE").is_none() {
        return;
    }
    let now = Instant::now();
    STARTUP_STARTED.set(Some(now));
    STARTUP_LAST.set(Some(now));
    eprintln!("mt-startup: {:>8.3} ms (+{:>7.3}) process entry", 0.0, 0.0);
}

pub(crate) fn startup_mark(label: &str) {
    let Some(started) = STARTUP_STARTED.get() else {
        return;
    };
    let now = Instant::now();
    let previous = STARTUP_LAST.replace(Some(now)).unwrap_or(started);
    eprintln!(
        "mt-startup: {:>8.3} ms (+{:>7.3}) {label}",
        now.duration_since(started).as_secs_f64() * 1_000.0,
        now.duration_since(previous).as_secs_f64() * 1_000.0,
    );
}

pub(crate) fn startup_mark_first_frame() {
    if STARTUP_STARTED.get().is_some() && !STARTUP_FIRST_FRAME_REPORTED.replace(true) {
        startup_mark("first frame submitted");
    }
}

pub(crate) fn startup_mark_first_content_frame() {
    if STARTUP_STARTED.get().is_some() && !STARTUP_FIRST_CONTENT_REPORTED.replace(true) {
        startup_mark("first PTY-content frame submitted");
    }
}

pub(crate) fn startup_mark_first_prompt_frame() {
    if STARTUP_FIRST_PROMPT_REPORTED.replace(true) {
        return;
    }
    if let Some(path) = std::env::var_os("MT_PERFORMANCE_SHELL_WITNESS_FILE")
        && let Err(error) = std::fs::write(&path, b"shell-prompt-presented\n")
    {
        eprintln!(
            "mt-performance: could not publish shell witness {}: {error}",
            std::path::Path::new(&path).display()
        );
    }
    if STARTUP_STARTED.get().is_some() {
        startup_mark("first prompt-ready frame submitted");
        STARTUP_STARTED.set(None);
    }
    // The tab microbenchmark must not overlap asynchronous startup of the first PTY.
    // Its initial call deliberately remained a no-op until this rendered prompt witness.
    schedule_tab_gate_autorun();
}

#[derive(Clone, Copy)]
struct LaunchContext {
    is_default: bool,
    from_notification: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitialWindowSchedule {
    None,
    NextTurn,
    AfterServiceTurn,
}

fn restoration_session_allowed(is_bundled: bool, has_mt_override: bool, restarting: bool) -> bool {
    is_bundled && !has_mt_override && !restarting
}

fn restore_windows_setting() -> bool {
    mt_gpu::settings_store::shared()
        .borrow()
        .get(mt_core::settings::Field::WindowRestoreWindows)
        .as_bool()
        .unwrap_or(false)
}

const QUIT_ALWAYS_KEEPS_WINDOWS: &str = "NSQuitAlwaysKeepsWindows";

/// Makes the explicit Metalterm setting win over macOS's global "Close windows when
/// quitting" preference. Clearing our app-domain override on opt-out leaves the user's
/// global policy untouched; non-restorable windows remain the authoritative off switch.
fn sync_quit_restoration_policy(enabled: bool) {
    let defaults = NSUserDefaults::standardUserDefaults();
    let Some(app_domain) = NSBundle::mainBundle().bundleIdentifier() else {
        return;
    };
    sync_quit_restoration_policy_in(&defaults, &app_domain, enabled);
}

fn sync_quit_restoration_policy_in(
    defaults: &NSUserDefaults,
    app_domain: &NSString,
    enabled: bool,
) {
    let key = NSString::from_str(QUIT_ALWAYS_KEEPS_WINDOWS);
    let app_owns_key = defaults
        .persistentDomainForName(app_domain)
        .is_some_and(|domain| domain.objectForKey(&key).is_some());
    if enabled {
        // `objectForKey:` merges registered and global defaults. The restoration setting
        // must write an app-domain value even when one of those lower-priority domains is
        // already `true`, otherwise changing the global preference can silently disable us.
        if !app_owns_key || !defaults.boolForKey(&key) {
            defaults.setBool_forKey(true, &key);
        }
    } else if app_owns_key {
        defaults.removeObjectForKey(&key);
    }
}

/// Configures the launch-wide restoration policy before `finishLaunching` can decode an
/// old archive. The observer exists only for an eligible opt-in launch.
fn prepare_window_restoration(app: &NSApplication) {
    let restarting = std::env::args_os().any(|arg| arg == "--mt-restart-activate");
    let has_mt_override =
        std::env::vars_os().any(|(key, _)| key.to_string_lossy().starts_with("MT_"));
    let allowed = restoration_session_allowed(
        NSBundle::mainBundle().bundleIdentifier().is_some(),
        has_mt_override,
        restarting,
    );
    let enabled = allowed && restore_windows_setting();
    RESTORATION_SESSION_ALLOWED.set(allowed);
    RESTORATION_ENABLED.set(enabled);
    RESTORATION_FINISHED.set(!enabled);
    INITIAL_WINDOW_SCHEDULED.set(false);

    // This must be in the app domain before finishLaunching asks AppKit to decode saved
    // windows. Suppressed test/restart processes never mutate the user's persistent key.
    if allowed {
        sync_quit_restoration_policy(enabled);
    }

    if !enabled {
        return;
    }
    let Some(delegate) = DELEGATE.with_borrow(|slot| slot.clone()) else {
        RESTORATION_FINISHED.set(true);
        return;
    };
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &delegate,
            sel!(applicationDidFinishRestoringWindows:),
            Some(NSApplicationDidFinishRestoringWindowsNotification),
            Some(app),
        );
    }
}

/// Queues the ordinary Home window after both AppKit restoration and launch-reason
/// decoding have completed. Whichever notification arrives second wins the gate.
fn maybe_schedule_initial_window() {
    if INITIAL_WINDOW_SCHEDULED.get() || !RESTORATION_FINISHED.get() {
        return;
    }
    let Some(launch) = LAUNCH_CONTEXT.get() else {
        return;
    };
    let schedule = initial_window_schedule(
        launch,
        has_terminal_window(),
        bring_up_launch(),
        restarting(),
        NSBundle::mainBundle().bundleIdentifier().is_some(),
    );
    if schedule == InitialWindowSchedule::None {
        return;
    }
    if let Some(mtm) = MainThreadMarker::new() {
        INITIAL_WINDOW_SCHEDULED.set(true);
        match schedule {
            InitialWindowSchedule::None => {}
            InitialWindowSchedule::NextTurn => schedule_initial_window(mtm),
            InitialWindowSchedule::AfterServiceTurn => {
                schedule_initial_window_after_service_turn(mtm)
            }
        }
    }
}

fn restored_view_key(view: &TerminalView) -> usize {
    std::ptr::from_ref(view).addr()
}

fn view_tree_contains(root: &NSView, wanted: &TerminalView) -> bool {
    if root
        .downcast_ref::<TerminalView>()
        .is_some_and(|view| std::ptr::eq(view, wanted))
    {
        return true;
    }
    root.subviews()
        .iter()
        .any(|child| view_tree_contains(&child, wanted))
}

fn restored_view_is_live(view: &TerminalView) -> bool {
    if !RESTORATION_ENABLED.get() {
        return false;
    }
    let Some(window) = view.window() else {
        return false;
    };
    if !window.isRestorable()
        || window
            .identifier()
            .as_deref()
            .is_none_or(|identifier| restoration_slot(&identifier.to_string()).is_none())
    {
        return false;
    }
    crate::window_background::tab_pane_root(view)
        .is_some_and(|root| view_tree_contains(&root, view))
}

/// Cancels launch-only restoration state for a pane that closed before its next-turn
/// selector. Removing by identity before the Objective-C address can be reused prevents
/// a later pane from inheriting an old CWD or layout.
pub(crate) fn discard_restored_pending(view: &TerminalView) {
    let key = restored_view_key(view);
    RESTORED_STARTS.with_borrow_mut(|entries| entries.retain(|candidate| *candidate != key));
    RESTORED_CWDS.with_borrow_mut(|entries| {
        if let Some(index) = entries.iter().position(|(candidate, _)| *candidate == key) {
            entries.swap_remove(index);
        }
    });
    RESTORED_LAYOUTS.with_borrow_mut(|entries| {
        if let Some(index) = entries.iter().position(|(candidate, _)| *candidate == key) {
            entries.swap_remove(index);
        }
    });
}

fn take_restored_start(view: &TerminalView) -> bool {
    let key = restored_view_key(view);
    RESTORED_STARTS.with_borrow_mut(|entries| {
        let Some(index) = entries.iter().position(|candidate| *candidate == key) else {
            return false;
        };
        entries.swap_remove(index);
        true
    })
}

fn start_restored_view(view: &TerminalView) {
    if !take_restored_start(view) || !restored_view_is_live(view) {
        discard_restored_pending(view);
        return;
    }
    apply_restored_layout(view);
    let _ = view.present_initial_frame();
    let cwd = take_restored_cwd(view);
    let pending = cwd.as_deref().map_or_else(
        || view.spawn_initial_session_async(),
        |cwd| view.spawn_initial_session_async_at(cwd),
    );
    view.start_clock_with_pending_session(pending);
    view.start_display_link();
    view.arm_bring_up_deadline();
}

fn take_restored_cwd(view: &TerminalView) -> Option<std::path::PathBuf> {
    let key = restored_view_key(view);
    RESTORED_CWDS.with_borrow_mut(|entries| {
        let index = entries
            .iter()
            .position(|(candidate, _)| *candidate == key)?;
        Some(entries.swap_remove(index).1)
    })
}

fn apply_restored_layout(view: &TerminalView) {
    let key = restored_view_key(view);
    let layout = RESTORED_LAYOUTS.with_borrow_mut(|entries| {
        let index = entries
            .iter()
            .position(|(candidate, _)| *candidate == key)?;
        Some(entries.swap_remove(index).1)
    });
    let Some(layout) = layout else { return };
    if let Some(window) = view.window() {
        crate::window_background::layout_all_tabs_for_restoration(&window);
    }
    // Pre-order: an inner split has no final length until every ancestor has its own.
    for (split, ratio) in layout.splits {
        let bounds = split.bounds();
        let (origin, total) = if split.isVertical() {
            (bounds.origin.x, bounds.size.width)
        } else {
            (bounds.origin.y, bounds.size.height)
        };
        let available = total - split.dividerThickness();
        if available.is_finite() && available > 0.0 {
            split.setPosition_ofDividerAtIndex(origin + available * ratio, 0);
            split.layoutSubtreeIfNeeded();
        }
    }
    for maximized in layout.maximized {
        maximized.maximize_from_restoration();
    }
}

fn schedule_restored_terminal(mut restored: RestoredTerminal) {
    // The pane the user was working in gets first claim on startup resources; every
    // other shell still launches on the same following run-loop turn.
    restored.panes.sort_by_key(|pane| !pane.focused);
    let Some(first) = restored.panes.first() else {
        return;
    };
    RESTORED_LAYOUTS.with_borrow_mut(|entries| {
        entries.push((restored_view_key(&first.view), restored.layout));
    });
    for pane in restored.panes {
        schedule_restored_display_link(pane);
    }
}

fn schedule_restored_display_link(pane: RestoredPane) {
    let key = restored_view_key(&pane.view);
    RESTORED_STARTS.with_borrow_mut(|entries| {
        if !entries.contains(&key) {
            entries.push(key);
        }
    });
    if let Some(cwd) = pane.cwd {
        // The first replacement shell has not emitted OSC 7 yet. Seed the opt-in cache
        // before handing the directory to its asynchronous spawn, so a quit/relaunch in
        // that interval encodes the same local path rather than dropping it.
        crate::view::seed_restoration_cwd_cache(&pane.view, &cwd);
        RESTORED_CWDS.with_borrow_mut(|entries| {
            entries.push((key, cwd.into()));
        });
    }
    let Some(delegate) = DELEGATE.with_borrow(|slot| slot.clone()) else {
        // The class callback cannot normally outlive the delegate. Keep the one-shot
        // state for debug probes, but leave the view inert in production rather than
        // binding a display link before AppKit has applied the restored screen.
        return;
    };
    unsafe {
        let _: () = msg_send![
            &*delegate,
            performSelector: sel!(startRestoredDisplayLink:),
            withObject: &*pane.view,
            afterDelay: 0.0f64,
        ];
    }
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

fn bring_up_launch() -> bool {
    std::env::var_os("MT_FORCE_ACTIVE").is_some()
        || std::env::var_os("MT_RUN_SECONDS").is_some()
        || std::env::var_os("MT_SETTINGS_WINDOW").is_some()
        || std::env::var_os("MT_SPLITS").is_some()
        || no_focus_automation()
}

/// An opt-in automation launch may need an on-screen window without becoming the frontmost
/// macOS application. `MT_FORCE_ACTIVE` remains the renderer/pacer override; this independent
/// switch controls only AppKit activation and keyboard focus.
fn no_focus_automation() -> bool {
    std::env::var("MT_TEST_NO_FOCUS").is_ok_and(|value| value == "1")
}

fn record_no_focus_state(app: &NSApplication, phase: &str) -> bool {
    if !no_focus_automation() {
        return true;
    }
    let inactive = !app.isActive();
    eprintln!(
        "mt-no-focus: {} inactive {phase}",
        if inactive { "PASS" } else { "FAIL" }
    );
    inactive
}

fn schedule_next_tab_for_gate(delegate: &AppDelegate, delay: f64) {
    unsafe {
        let _: () = msg_send![
            delegate,
            performSelector: sel!(openNextTabForGate),
            withObject: std::ptr::null::<AnyObject>(),
            afterDelay: delay,
        ];
    }
}

/// Starts the tab-latency driver's in-process delivery. Its clocks begin inside
/// `open_tab_starting`, so removing the old Accessibility/Command-T delivery does not
/// remove any measured work; menu and chord routing remain covered by the AppKit E2E suite.
fn schedule_tab_gate_autorun() {
    let count = *TAB_GATE_AUTORUN_COUNT.get_or_init(|| {
        std::env::var("MT_TAB_GATE_AUTORUN")
            .ok()?
            .parse::<usize>()
            .ok()
            .filter(|count| *count > 0)
    });
    let Some(count) = count else { return };
    if *TAB_TRACE_ENABLED.get_or_init(|| std::env::var_os("MT_TAB_TRACE").is_some())
        && !STARTUP_FIRST_PROMPT_REPORTED.get()
    {
        return;
    }
    if TAB_GATE_AUTORUN_STARTED.replace(true) {
        return;
    }
    TAB_GATE_AUTORUN_REMAINING.set(count);
    let Some(delegate) = DELEGATE.with_borrow(|slot| slot.clone()) else {
        eprintln!("mt-tab-open: autorun has no application delegate");
        return;
    };
    schedule_next_tab_for_gate(&delegate, 0.05);
}

fn run_next_tab_for_gate(delegate: &AppDelegate) {
    let remaining = TAB_GATE_AUTORUN_REMAINING.get();
    if remaining == 0 {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let opened = tab_parent_window(mtm)
        .is_some_and(|parent| open_tab_starting(&parent, TabDirectory::Inherit));
    if !opened {
        TAB_GATE_AUTORUN_REMAINING.set(0);
        eprintln!("mt-tab-open: autorun could not find or open a terminal tab");
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    if !record_no_focus_state(&app, "after tab") {
        TAB_GATE_AUTORUN_REMAINING.set(0);
        return;
    }
    TAB_GATE_AUTORUN_REMAINING.set(remaining - 1);
    if remaining > 1 {
        // Keep adjacent requests on separate main-loop turns, like the old external
        // driver, while avoiding an arbitrary delay inside the measured request itself.
        schedule_next_tab_for_gate(delegate, 0.05);
    }
}

fn restarting() -> bool {
    std::env::args_os().any(|arg| arg == "--mt-restart-activate")
}

/// How to bootstrap a launch after AppKit has finished restoring windows.
///
/// A Service and an unrecognized saved-state archive are both reported as non-default, and
/// AppKit provides no finer launch-reason key. The ambiguous case therefore gets one whole
/// Service turn before the same guarded Home opener runs; if the provider succeeded,
/// `has_terminal_window` makes that opener a no-op.
fn initial_window_schedule(
    launch: LaunchContext,
    has_terminal: bool,
    bring_up: bool,
    restarting: bool,
    is_bundled: bool,
) -> InitialWindowSchedule {
    if has_terminal {
        return InitialWindowSchedule::None;
    }
    if launch.is_default || launch.from_notification || bring_up || restarting || !is_bundled {
        InitialWindowSchedule::NextTurn
    } else {
        InitialWindowSchedule::AfterServiceTurn
    }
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
        if slot
            .as_ref()
            .is_some_and(|owner| std::ptr::eq(&*owner.pane, view))
        {
            slot.take();
        }
    });
}

#[cfg(feature = "agent-bridge")]
pub(crate) fn agent_views() -> Vec<Retained<TerminalView>> {
    LIVE_VIEWS.with_borrow(Clone::clone)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HoverOwnerKey {
    window: usize,
    tab: Option<crate::tab_model::TabId>,
    pane: usize,
}

struct HoverOwner {
    key: HoverOwnerKey,
    pane: Retained<TerminalView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverOwnerUpdate {
    Keep,
    Set(Option<HoverOwnerKey>),
}

/// Pure ownership policy behind [`claim_link_hover`].
///
/// A positive claim follows the one process-wide pointer and may replace an owner in any
/// window. A clear is narrower: it may release only an owner in the caller's own window.
/// That distinction lets a real key/modifier transition put its hover out without giving
/// an unselected custom tab's maintenance pump authority over the selected tab.
fn hover_owner_update(
    current: Option<HoverOwnerKey>,
    caller_window: usize,
    caller_tab: Option<crate::tab_model::TabId>,
    next: Option<HoverOwnerKey>,
) -> HoverOwnerUpdate {
    match (current, next) {
        (old, new) if old == new => HoverOwnerUpdate::Keep,
        (Some(owner), None) if owner.window != caller_window || owner.tab != caller_tab => {
            HoverOwnerUpdate::Keep
        }
        (_, new) => HoverOwnerUpdate::Set(new),
    }
}

/// Records the pane that now owns the ⌘-hover, and hands back the pane that owned it
/// before when that was a different one and still has an underline to put out.
///
/// The old pane is handed back rather than cleared here, for `broadcast_settings`'
/// reason: clearing reaches into a renderer and into AppKit's cursor, and none of that
/// may run while this cell is borrowed.
///
/// `caller` scopes a negative claim by both window and stable custom `TabId`. On a clear
/// there is no target pane, so recovering scope from `pane` would let a hidden tab in the
/// same window extinguish the selected tab's live hover.
pub(crate) fn claim_link_hover(
    caller: &TerminalView,
    pane: Option<&TerminalView>,
) -> Option<Retained<TerminalView>> {
    HOVER_PANE.with_borrow_mut(|slot| {
        // Preserve the ordinary no-Command pump path: no pointer identity work and no
        // retain traffic while there is neither a live owner nor a new positive claim.
        if slot.is_none() && pane.is_none() {
            return None;
        }
        let window = caller.window()?;
        let caller_window = std::ptr::from_ref(&*window).addr();
        let caller_tab = crate::window_background::tab_id_for_view(caller);
        let next = pane.map(|pane| HoverOwnerKey {
            window: pane
                .window()
                .map_or(caller_window, |window| std::ptr::from_ref(&*window).addr()),
            tab: crate::window_background::tab_id_for_view(pane),
            pane: std::ptr::from_ref(pane).addr(),
        });
        let update = hover_owner_update(
            slot.as_ref().map(|owner| owner.key),
            caller_window,
            caller_tab,
            next,
        );
        let HoverOwnerUpdate::Set(next) = update else {
            return None;
        };
        let previous = slot.take().map(|owner| owner.pane);
        *slot = next.zip(pane).map(|(key, pane)| HoverOwner {
            key,
            pane: pane.retain(),
        });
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
    // Opacity still has a per-pane half (each CAMetalLayer), but blur, the NSWindow
    // surface and Reduce Transparency belong to the window. Synchronize them after all
    // panes have adopted the shared document, exactly once per window instead of once per
    // split child. Settings and terminal auxiliary windows are harmless no-ops because
    // only terminal windows own a WindowContentView.
    crate::window_background::sync_all();
    sync_window_restoration();
}

/// Starts a replacement app process, then ends this one.
///
/// A shell integration choice such as `Input dock` is installed while a session starts, so
/// a process restart is the only honest way to apply it everywhere. The successor receives an
/// internal activation argument, which brings its window to the front instead of leaving it
/// behind the process that initiated the restart. Spawning succeeds before `terminate:` is
/// sent; a failure therefore leaves this app and its sessions alive.
///
/// `mtm` is used by the caller after this returns, so `sharedApplication` is not
/// re-entered here.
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
    crate::window_background::repaint_tab_header_update_badges();
    crate::settings_ui::repaint_update_available();
}

/// Live terminal windows newest-first, for menus that must name a destination even
/// when AppKit's z-order is unavailable (hidden app, modal session).
pub(crate) fn terminal_windows_newest_first() -> Vec<Retained<NSWindow>> {
    LIVE_VIEWS.with_borrow(|views| {
        let mut windows = Vec::new();
        for view in views.iter().rev() {
            if let Some(window) = view.window()
                && !windows
                    .iter()
                    .any(|existing: &Retained<NSWindow>| std::ptr::eq(&**existing, &*window))
            {
                windows.push(window);
            }
        }
        windows
    })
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
    startup_trace_begin();
    // First thing, before any window exists: a failure during start-up is exactly the one
    // a tester cannot report, because nothing is on screen yet to report it from.
    crate::diag::init();
    startup_mark("diagnostics ready");
    // The app is the process that *should* read the user's `shell.*`; a test binary is not,
    // and `mt-core` defaults to reading no file so that it cannot be. `R9e-07`.
    mt_core::set_shell_settings(mt_core::ShellSettings::UserConfig);
    let mtm = MainThreadMarker::new().expect("mt-shell::run must be called on the main thread");
    // A terminal is a raw-key surface, so held text keys repeat instead of opening the
    // AppKit accent picker. Registering a fallback is process-local and non-persistent;
    // the per-view transaction still guarantees repeats if a higher-priority user domain
    // explicitly enables ApplePressAndHold.
    register_terminal_keyboard_defaults();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    startup_mark("AppKit application ready");
    install_delegate(mtm, &app);
    prepare_window_restoration(&app);
    // Before the first window: a chord that is not in the menu when a window which is not
    // a terminal becomes key is a chord that does nothing at all.
    crate::menu::install(mtm, &app);
    startup_mark("delegate, restoration and menus ready");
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
    startup_mark("shared GPU context ready");
    // Register only after the GPU is ready, but before `finishLaunching`: pbs may deliver
    // the pending Service during launch completion, and the exact-directory window should
    // win before the ordinary bootstrap is queued. Calling `finishLaunching` explicitly
    // also gives the delegate the documented launch-reason bit; `run` does not finish twice.
    crate::services::install(mtm, &app);
    startup_mark("Services registered");
    app.finishLaunching();
    startup_mark("finishLaunching returned");
    #[cfg(feature = "agent-bridge")]
    let _agent_bridge = match crate::agent_bridge::start_from_args() {
        Ok(bridge) => bridge,
        Err(error) => {
            crate::diag::log(format_args!("agent bridge: {error}"));
            fatal(mtm, "Metalterm Agent Bridge cannot start", &error);
            return;
        }
    };
    // Usually already handled by one of the two launch notifications. Kept as a cheap
    // safety call because both paths are idempotent through `INITIAL_WINDOW_SCHEDULED`.
    maybe_schedule_initial_window();
    app.run();
}

/// Builds the ordinary first window after the run loop has offered a pending Service
/// request the chance to create its exact-directory window first.
fn open_initial_window(mtm: MainThreadMarker) {
    startup_mark("initial-window callback entered");
    if has_terminal_window() {
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |s| s.backingScaleFactor());
    let Some(ctx) = context() else { return };
    startup_mark("screen and shared context selected");
    let renderer = match Renderer::new(ctx, scale) {
        Ok(r) => r,
        Err(e) => {
            fatal(mtm, "Metalterm cannot start", &e.to_string());
            return;
        }
    };
    startup_mark("renderer and glyph atlas ready");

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
    let (window, restored) = make_window(mtm, frame, true, None);
    startup_mark("NSWindow ready");
    let view = TerminalView::new(mtm, frame, renderer);
    startup_mark("terminal view ready");
    crate::window_background::install(&window, &view, mtm);
    window.makeFirstResponder(Some(&view));

    // An explicit bring-up placement outranks the restored frame: a saved frame on
    // another display would otherwise make `MT_PREFER_MAX_REFRESH` measure the wrong
    // panel with nothing said about it.
    if !center_on_requested_screen_for_bring_up(&window, mtm) && !restored {
        window.center();
    }
    #[cfg(feature = "agent-bridge")]
    crate::agent_bridge::place_compact_window(&window, mtm);
    let activate_after_restart = std::env::args_os().any(|arg| arg == "--mt-restart-activate");
    if no_focus_automation() {
        // Ordering without activation leaves keyboard focus with the application the
        // developer was using when the probe began.
        window.orderFrontRegardless();
        startup_mark("window ordered front");
        let _ = record_no_focus_state(&app, "after initial window");
    } else {
        window.makeKeyAndOrderFront(None);
        startup_mark("window ordered front");
        if std::env::var_os("MT_FORCE_ACTIVE").is_some() || activate_after_restart {
            // Test bring-ups and a replacement after Input dock changes both need to come to
            // the front. An occluded test window is throttled, and an occluded replacement
            // looks lost.
            window.orderFrontRegardless();
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        } else {
            app.activate();
        }
    }

    // Only now does the view have a screen, which is what both its backing scale and the
    // display link bind to. Submit the themed first frame before forking, so no shell,
    // startup file or plugin can contend with the window's critical path. The resize it
    // performs also establishes the real grid: startup files may inspect TIOCGWINSZ
    // immediately, and a corrective SIGWINCH after seeing the constructor's 1x1 grid is
    // too late. Fork/exec then runs off the main thread while the already-committed frame
    // reaches the display.
    let _ = view.present_initial_frame();
    let pending_session = view.spawn_initial_session_async();
    startup_mark("PTY session spawn dispatched");
    let _ = view.start_clock_with_pending_session(pending_session);
    startup_mark("PTY session adoption scheduled");
    view.start_display_link();
    startup_mark("display link started");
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

    schedule_tab_gate_autorun();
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

const RESTORATION_IDENTIFIER_PREFIX: &str = "metalterm-terminal-";

fn restoration_identifier(slot: u32) -> String {
    format!("{RESTORATION_IDENTIFIER_PREFIX}{slot}")
}

fn restoration_slot(identifier: &str) -> Option<u32> {
    let slot = identifier
        .strip_prefix(RESTORATION_IDENTIFIER_PREFIX)?
        .parse::<u32>()
        .ok()?;
    (restoration_identifier(slot) == identifier).then_some(slot)
}

fn next_restoration_slot(mtm: MainThreadMarker) -> u32 {
    let windows = NSApplication::sharedApplication(mtm).windows();
    (0u32..)
        .find(|slot| {
            let wanted = NSString::from_str(&restoration_identifier(*slot));
            !windows
                .iter()
                .any(|window| window.identifier().as_deref() == Some(&wanted))
        })
        .unwrap_or(0)
}

/// Marks one terminal window for AppKit's archive, or explicitly removes every piece of
/// restoration identity. Settings windows never pass through this function.
fn configure_terminal_window_restoration(
    window: &NSWindow,
    mtm: MainThreadMarker,
    restored_identifier: Option<&NSString>,
) {
    if !RESTORATION_ENABLED.get() {
        window.setRestorable(false);
        unsafe { window.setRestorationClass(None) };
        window.setIdentifier(None);
        return;
    }

    let generated;
    let identifier = if let Some(identifier) = restored_identifier {
        identifier
    } else {
        generated = NSString::from_str(&restoration_identifier(next_restoration_slot(mtm)));
        &generated
    };
    window.setIdentifier(Some(identifier));
    // Apple's current AppKit guidance pairs every restorable non-document window with a
    // unique frame-autosave name. Ordinary independent windows already have the app's
    // historical `metalterm-window-N` name; tabs and windows recreated by the restoration
    // callback do not, so use their unique restoration identifier for that role. Do not
    // call `setFrameUsingName` here: AppKit applies the authoritative decoded frame and
    // Space after the completion handler receives this window.
    if window.frameAutosaveName().length() == 0 {
        let _ = window.setFrameAutosaveName(identifier);
    }
    unsafe { window.setRestorationClass(Some(AppDelegate::class())) };
    window.setRestorable(true);
}

/// Removes an opt-in-only frame name and, if the native tab group has no historical frame
/// owner, hands one representative back to the app's pre-existing frame mechanism.
fn preserve_frame_when_disabling_restoration(window: &NSWindow, mtm: MainThreadMarker) {
    let Some(identifier) = window.identifier() else {
        return;
    };
    if restoration_slot(&identifier.to_string()).is_none() {
        return;
    }
    let restoration_name = window.frameAutosaveName();
    if *restoration_name != *identifier {
        // This is an ordinary window's pre-existing `metalterm-window-N` name. It is
        // exactly the default-off mechanism and must survive an on/off round trip.
        return;
    }

    let (representative, has_historical_name) = window.tabGroup().map_or_else(
        || (Some(window.retain()), false),
        |group| {
            let members = group.windows();
            let representative = group.selectedWindow().or_else(|| members.iter().next());
            let has_historical_name = members.iter().any(|member| {
                let name = member.frameAutosaveName();
                name.length() != 0 && restoration_slot(&name.to_string()).is_none()
            });
            (representative, has_historical_name)
        },
    );
    let should_inherit_default_frame = !has_historical_name
        && representative
            .as_deref()
            .is_some_and(|candidate| std::ptr::eq(candidate, window));

    // Empty is NSWindow's documented "no autosave" name. Remove the opt-in defaults
    // entry too, so repeatedly enabling the feature cannot accumulate stale frame keys.
    let empty = NSString::from_str("");
    let _ = window.setFrameAutosaveName(&empty);
    NSWindow::removeFrameUsingName(&restoration_name, mtm);

    if should_inherit_default_frame {
        let name = NSString::from_str(&frame_slot_name(next_frame_slot(mtm)));
        if window.setFrameAutosaveName(&name) {
            window.saveFrameUsingName(&name);
        }
    }
}

/// Applies a live switch change to existing terminals. A suppressed bring-up remains
/// suppressed even if its test config says otherwise.
fn sync_window_restoration() {
    let enabled = RESTORATION_SESSION_ALLOWED.get() && restore_windows_setting();
    if RESTORATION_SESSION_ALLOWED.get() {
        sync_quit_restoration_policy(enabled);
    }
    let was_enabled = RESTORATION_ENABLED.replace(enabled);
    if was_enabled == enabled {
        return;
    }
    if !enabled {
        crate::view::clear_restoration_cwd_cache();
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let mut windows: Vec<Retained<NSWindow>> = Vec::new();
    LIVE_VIEWS.with_borrow(|views| {
        for view in views {
            if let Some(window) = view.window()
                && !windows
                    .iter()
                    .any(|existing| std::ptr::eq(&**existing, &*window))
            {
                windows.push(window);
            }
        }
    });
    for window in windows {
        if was_enabled && !enabled {
            preserve_frame_when_disabling_restoration(&window, mtm);
        }
        configure_terminal_window_restoration(&window, mtm, None);
    }
    NSApplication::sharedApplication(mtm).invalidateRestorableState();
}

/// Marks only the affected window dirty after a pane-tree, divider or focus mutation.
/// It is never called from rendering, parsing, PTY pumping or ordinary keyboard input.
pub(crate) fn invalidate_window_restoration(window: &NSWindow) {
    if RESTORATION_ENABLED.get() && window.isRestorable() {
        #[cfg(debug_assertions)]
        RESTORATION_INVALIDATIONS.set(RESTORATION_INVALIDATIONS.get() + 1);
        window.invalidateRestorableState();
    }
}

/// Forces a fresh archive immediately before Sparkle replaces and relaunches the app.
/// This is the key cold-path detail shared with Ghostty: relying on an earlier layout or
/// CWD invalidation can leave the saved visual surface older than the pixels on screen.
pub(crate) fn invalidate_restoration_for_update_relaunch() {
    if !RESTORATION_ENABLED.get() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.invalidateRestorableState();
    for window in app.windows() {
        invalidate_window_restoration(&window);
    }
}

/// Cheap gate for the existing 20 Hz pane pump. Disabled (the default), cwd tracking is
/// one thread-local boolean read and performs no string comparison or allocation.
pub(crate) fn window_restoration_enabled() -> bool {
    RESTORATION_ENABLED.get()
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
fn make_window(
    mtm: MainThreadMarker,
    frame: NSRect,
    remember: bool,
    restored_identifier: Option<&NSString>,
) -> (Retained<NSWindow>, bool) {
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
    startup_mark("NSWindow allocated");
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
    startup_mark("window titlebar configured");
    // Terminal tabs are owned by WindowContentView. Opt out before the window is shown so
    // AppKit never creates a native strip or silently merges independent Cmd-N windows.
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    window.setMinSize(NSSize::new(400.0, 240.0));
    unsafe { window.setReleasedWhenClosed(false) };
    startup_mark("window behavior configured");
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
    startup_mark("window frame restored");
    configure_terminal_window_restoration(&window, mtm, restored_identifier);
    startup_mark("window restoration configured");
    (window, saved)
}

/// Constructs a hidden terminal for AppKit restoration. Presentation is intentionally
/// absent: `center`, ordering, and activation here would overwrite the decoded Space and
/// window ordering before AppKit has applied them.
struct RestoredTerminal {
    window: Retained<NSWindow>,
    panes: Vec<RestoredPane>,
    layout: RestoredLayout,
}

struct RestoredPane {
    view: Retained<TerminalView>,
    cwd: Option<String>,
    focused: bool,
}

struct BuiltLayout {
    root: Retained<NSView>,
    panes: Vec<RestoredPane>,
    splits: Vec<(Retained<NSSplitView>, f64)>,
    maximized: Option<Retained<TerminalView>>,
}

struct RestoredLayout {
    splits: Vec<(Retained<NSSplitView>, f64)>,
    maximized: Vec<Retained<TerminalView>>,
}

fn build_restored_layout(
    node: &LayoutNode,
    mtm: MainThreadMarker,
    frame: NSRect,
    ctx: &Rc<GpuContext>,
    scale: f64,
) -> Option<BuiltLayout> {
    match node {
        LayoutNode::Pane {
            cwd,
            surface,
            focused,
            maximized,
        } => {
            let renderer = Renderer::new(Rc::clone(ctx), scale).ok()?;
            let view = TerminalView::new(mtm, frame, renderer);
            if let Some(surface) = surface.clone() {
                view.install_restoration_surface(surface);
            }
            Some(BuiltLayout {
                root: Retained::into_super(view.clone()),
                panes: vec![RestoredPane {
                    view: view.clone(),
                    cwd: cwd.clone(),
                    focused: *focused,
                }],
                splits: Vec::new(),
                maximized: maximized.then_some(view),
            })
        }
        LayoutNode::Split {
            vertical,
            ratio,
            first,
            second,
        } => {
            let split = PaneSplitView::new(mtm, frame, *vertical);
            let mut first = build_restored_layout(first, mtm, frame, ctx, scale)?;
            let mut second = build_restored_layout(second, mtm, frame, ctx, scale)?;
            split.addSubview(&first.root);
            split.addSubview(&second.root);
            split.adjustSubviews();
            first.panes.append(&mut second.panes);
            let split: Retained<NSSplitView> = Retained::into_super(split);
            let mut splits = Vec::with_capacity(1 + first.splits.len() + second.splits.len());
            splits.push((split.clone(), *ratio));
            splits.append(&mut first.splits);
            splits.append(&mut second.splits);
            Some(BuiltLayout {
                root: Retained::into_super(split),
                panes: first.panes,
                splits,
                maximized: first.maximized.or(second.maximized),
            })
        }
    }
}

fn restore_terminal_window(identifier: &NSString, coder: &NSCoder) -> Option<RestoredTerminal> {
    let identifier_text = identifier.to_string();
    restoration_slot(&identifier_text)?;
    let mtm = MainThreadMarker::new()?;
    if NSApplication::sharedApplication(mtm)
        .windows()
        .iter()
        .any(|window| window.identifier().as_deref() == Some(identifier))
    {
        // A valid archive produced by this build cannot contain a duplicate, but rejecting
        // one keeps a damaged archive from creating two live windows with one identity.
        return None;
    }
    let ctx = context()?;
    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |screen| screen.backingScaleFactor());
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), DEFAULT_SIZE);
    let (window, _) = make_window(mtm, frame, false, Some(identifier));
    let state = crate::window_restore::decode_window(coder).unwrap_or_else(WindowArchive::single);
    let content = NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size);
    let mut installs = Vec::with_capacity(state.tabs.len());
    let mut panes = Vec::new();
    let mut splits = Vec::new();
    let mut maximized = Vec::new();
    for (index, tab) in state.tabs.iter().enumerate() {
        let built = build_restored_layout(&tab.root, mtm, content, &ctx, scale)?;
        let focus = built
            .panes
            .iter()
            .find(|pane| pane.focused)
            .or_else(|| built.panes.first())?
            .view
            .clone();
        let focus: Retained<NSView> = Retained::into_super(focus);
        let selected = index == state.selected;
        panes.extend(built.panes.into_iter().map(|mut pane| {
            pane.focused &= selected;
            pane
        }));
        splits.extend(built.splits);
        if let Some(pane) = built.maximized {
            maximized.push(pane);
        }
        installs.push(crate::window_background::RestoredTabInstall {
            root: built.root,
            title: tab.title.clone(),
            rename: tab.rename.clone(),
            focus: Some(focus),
        });
    }
    crate::window_background::install_restored_tabs(&window, installs, state.selected, mtm)?;
    if let Some(label) = state
        .tabs
        .get(state.selected)
        .map(|tab| tab.rename.as_deref().unwrap_or(&tab.title))
        && !label.is_empty()
    {
        window.setTitle(&NSString::from_str(label));
    }
    // The bounded visible surface remains while every restored pane's fresh shell starts;
    // it is not a PTY/process checkpoint and yields atomically at the first real glyph.
    // Shell dispatch waits until AppKit applies the archived frame and screen rather than
    // starting here against the placeholder rectangle.
    EXTRA_WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
    Some(RestoredTerminal {
        window,
        panes,
        layout: RestoredLayout { splits, maximized },
    })
}

#[derive(Clone, Copy)]
enum TabDirectory<'a> {
    Inherit,
    Exact(&'a std::path::Path),
}

pub(crate) fn open_tab(parent: &NSWindow) {
    let _ = open_tab_starting(parent, TabDirectory::Inherit);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn open_tab_for_probe(parent: &NSWindow) -> bool {
    open_tab_starting(parent, TabDirectory::Inherit)
}

fn open_tab_starting(parent: &NSWindow, directory: TabDirectory<'_>) -> bool {
    // Admission precedes CWD discovery and every renderer/view/session allocation. The
    // append path checks again at the ownership boundary, but a rejected Command-T must
    // remain a genuinely cheap no-op.
    if !can_open_tab_in(parent) {
        return false;
    }
    let mut trace = TabOpenTrace::begin();
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(ctx) = context() else { return false };
    // Capture the old tab's directory before AppKit switches the selected window and first
    // responder. The worker receives an owned copy, so no AppKit object crosses threads.
    let inherited = matches!(directory, TabDirectory::Inherit)
        .then(|| {
            parent
                .firstResponder()
                .and_then(|responder| responder.downcast::<TerminalView>().ok())
                .or_else(|| {
                    crate::window_background::pane_root(parent)
                        .and_then(|content| content.downcast::<TerminalView>().ok())
                })
                .and_then(|pane| pane.session_cwd())
                .map(std::path::PathBuf::from)
        })
        .flatten();
    let initial_directory = match directory {
        TabDirectory::Inherit => inherited.as_deref(),
        TabDirectory::Exact(directory) => Some(directory),
    };
    let initial_title = crate::view::initial_directory_title(initial_directory);
    let renderer = match Renderer::new(ctx, parent.backingScaleFactor()) {
        Ok(renderer) => renderer,
        Err(error) => {
            eprintln!("metalterm: cannot open tab: {error}");
            return false;
        }
    };
    if let Some(trace) = trace.as_mut() {
        trace.mark("renderer ready");
    }
    let frame = crate::window_background::tab_content_rect(parent)
        .unwrap_or_else(|| NSRect::new(NSPoint::ZERO, parent.contentLayoutRect().size));
    let view = TerminalView::new(mtm, frame, renderer);
    if !crate::window_background::append_tab(parent, &view, mtm, &initial_title) {
        return false;
    }
    if let Some(trace) = trace.as_mut() {
        trace.mark("terminal view joined single-window controller");
    }
    parent.makeFirstResponder(Some(&view));
    if let Some(trace) = trace.as_mut() {
        trace.mark("custom tab selected");
    }
    // Joining the custom controller establishes its real content layout. Dispatch the shell
    // from that exact grid now, while the header is still selecting the new member:
    // fork/exec and the tab transition then overlap instead of forming two serial
    // waits. `present_initial_frame` below deliberately does not poll PTY output, so the
    // worker can finish without competing for renderer state.
    let pending = match directory {
        TabDirectory::Inherit => view.spawn_initial_session_async_in(inherited.as_deref()),
        TabDirectory::Exact(directory) => view.spawn_initial_session_async_at(directory),
    };
    if let Some(trace) = trace.as_mut() {
        trace.mark("PTY session spawn dispatched");
    }
    parent.makeKeyAndOrderFront(None);
    if let Some(trace) = trace.as_mut() {
        trace.mark("tab ordered front");
    }
    // The tab is already visible: submit its themed frame while the worker owns every
    // filesystem, shell-integration, fork/exec and I/O-thread setup step. This mirrors the
    // cold-window path and keeps even a pathological spawn from making the custom tab
    // switch feel hung.
    let _ = view.present_initial_frame();
    if let Some(trace) = trace.as_mut() {
        trace.mark("first frame submitted");
    }
    let attached = view
        .start_clock_with_pending_session_from(pending, trace.as_ref().map(|trace| trace.started));
    if let Some(trace) = trace.as_mut() {
        trace.mark(if attached {
            "PTY session attached before return"
        } else {
            "PTY session completion callback armed"
        });
    }
    view.start_display_link();
    if let Some(trace) = trace.as_mut() {
        trace.mark("display link started; request returned");
    }
    true
}

/// The window a menu-driven "New Tab" should join.
///
/// The key/main window is not enough by itself: opening Settings makes *it* main, and a
/// terminal tab has no business joining that panel. The main window counts only when it is
/// itself a terminal; otherwise AppKit's front-to-back window order finds the terminal the
/// user most recently had in front. Falling back to the first registered pane would choose
/// the oldest arbitrary window after Settings takes main-window status.
fn tab_parent_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let app = NSApplication::sharedApplication(mtm);
    if let Some(key) = app.keyWindow()
        && live_terminal_window(&key)
    {
        return Some(key);
    }
    if let Some(main) = app.mainWindow()
        && live_terminal_window(&main)
    {
        return Some(main);
    }
    if let Some(ordered) = app
        .orderedWindows()
        .iter()
        .find(|window| live_terminal_window(window))
    {
        return Some(ordered);
    }
    // AppKit may omit every terminal from orderedWindows while the application is hidden.
    // The lifecycle registry excludes retained closed windows, and newest-first is the
    // least surprising deterministic fallback when no z-order exists.
    LIVE_VIEWS.with_borrow(|views| {
        views
            .iter()
            .rev()
            .filter_map(|view| view.window())
            .find(|window| live_terminal_window(window))
    })
}

/// Exact per-window admission used by the custom plus control and the creation path.
#[must_use]
pub(crate) fn can_open_tab_in(parent: &NSWindow) -> bool {
    !crate::close::confirmation_pending()
        && parent.attachedSheet().is_none()
        && live_terminal_window(parent)
        && crate::window_restore::can_add_single_pane_tab(parent)
}

/// Whether the frontmost terminal can accept New Tab. Menu validation calls this same
/// preflight, so Command-T is disabled at the restoration boundary before dispatch.
#[must_use]
pub(crate) fn can_open_tab() -> bool {
    MainThreadMarker::new()
        .and_then(tab_parent_window)
        .as_deref()
        .is_some_and(can_open_tab_in)
}

/// Refreshes every live header after an application-modal or window sheet edge.
/// This allocates only for those rare UI transitions; ordinary tab and pane mutations
/// call the single-window refresh directly.
pub(crate) fn sync_new_tab_admission_for_all_windows() {
    let mut windows: Vec<Retained<NSWindow>> = Vec::new();
    LIVE_VIEWS.with_borrow(|views| {
        for view in views {
            if let Some(window) = view.window()
                && !windows
                    .iter()
                    .any(|existing| std::ptr::eq(&**existing, &*window))
            {
                windows.push(window);
            }
        }
    });
    for window in windows {
        crate::window_background::sync_new_tab_admission(&window);
    }
}

/// Opens a menu-driven tab in the terminal that originated the action when AppKit supplies
/// one, otherwise in the frontmost terminal window.
///
/// `NSMenuItem` is the sender for an ordinary menu/key-equivalent dispatch and therefore
/// needs the frontmost fallback. Programmatic target/action delivery may preserve the
/// originating `TerminalView`; honoring it avoids silently attaching a session to another
/// live window when the application is inactive and consequently has no key window.
pub(crate) fn open_tab_from_sender_or_frontmost(sender: Option<&AnyObject>, mtm: MainThreadMarker) {
    if crate::close::confirmation_pending() {
        return;
    }
    if let Some(parent) = sender
        .and_then(|sender| sender.downcast_ref::<TerminalView>())
        .and_then(|view| view.window())
        .filter(|window| live_terminal_window(window))
    {
        open_tab(&parent);
        return;
    }
    if let Some(parent) = tab_parent_window(mtm) {
        open_tab(&parent);
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_parent_window_number_for_probe(mtm: MainThreadMarker) -> Option<isize> {
    tab_parent_window(mtm).map(|window| window.windowNumber())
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
    if crate::close::confirmation_pending() {
        return;
    }
    let _ = open_window_starting(mtm, None);
}

/// Moves one existing custom tab into a new independent terminal window.
///
/// The destination window is allocated before the source controller is mutated, then the
/// existing tab wrapper is adopted verbatim. This is a view/window ownership transaction,
/// not a new terminal launch: PTYs, scrollback, split trees, and renderers remain alive.
pub(crate) fn detach_tab_to_new_window(
    parent: &NSWindow,
    index: usize,
) -> Option<Retained<NSWindow>> {
    if crate::window_background::tab_count(parent) <= 1 {
        return None;
    }
    let mtm = MainThreadMarker::new()?;
    let source_frame = parent.frame();
    let (window, _) = make_window(mtm, source_frame, true, None);
    // A detached tab starts exactly over its source window. The continuing native window
    // drag applies the pointer delta from there, while the assigned autosave name still
    // remembers wherever the user finally drops it.
    window.setFrame_display(source_frame, false);
    let Some(id) = crate::window_background::tab_id_at(parent, index) else {
        window.close();
        return None;
    };
    // Seed the fresh controller with the stable ID first so the ownership transaction
    // below adopts the existing record instead of duplicating its identity.
    if !crate::window_background::prepare_detached_window(&window, id, mtm) {
        window.close();
        return None;
    }
    if !crate::window_background::transfer_tab_into_seeded(parent, id, &window) {
        window.close();
        return None;
    }
    invalidate_window_restoration(parent);
    invalidate_window_restoration(&window);
    window.makeKeyAndOrderFront(None);
    EXTRA_WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
    Some(window)
}

/// Debug-only bridge for the AppKit lifecycle probe. It invokes the shipped transaction.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn detach_tab_for_probe(parent: &NSWindow, index: usize) -> Option<Retained<NSWindow>> {
    detach_tab_to_new_window(parent, index)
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
    let (window, restored) = make_window(mtm, frame, true, None);
    let view = TerminalView::new(mtm, frame, renderer);
    crate::window_background::install(&window, &view, mtm);
    window.makeFirstResponder(Some(&view));
    if !restored {
        window.center();
    }
    #[cfg(feature = "agent-bridge")]
    crate::agent_bridge::place_compact_window(&window, mtm);
    window.makeKeyAndOrderFront(None);
    let _ = view.present_initial_frame();
    let pending = if let Some(directory) = directory {
        view.spawn_initial_session_async_at(directory)
    } else {
        view.spawn_initial_session_async()
    };
    let _ = view.start_clock_with_pending_session(pending);
    view.start_display_link();
    // Same reasoning as `open_tab`: AppKit's own retain of an on-screen window is not
    // something this code wants to depend on to keep it alive across the FFI boundary.
    EXTRA_WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
    Some(window)
}

/// Opens every directory from one Finder Service request.
///
/// With an existing terminal, every destination joins its custom tab controller. On a cold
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

/// Debug-only bridge for the main-thread AppKit integration probe. It invokes the shipped
/// configuration function without making test support part of release binaries.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn configure_window_restoration_for_probe(
    window: &NSWindow,
    mtm: MainThreadMarker,
    enabled: bool,
) {
    let previous = RESTORATION_ENABLED.replace(enabled);
    configure_terminal_window_restoration(window, mtm, None);
    RESTORATION_ENABLED.set(previous);
}

/// Debug-only bridge for the off-transition portion of the AppKit integration probe.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn preserve_frame_for_restoration_probe(window: &NSWindow, mtm: MainThreadMarker) {
    preserve_frame_when_disabling_restoration(window, mtm);
}

/// Debug-only state gate for the main-thread restoration callback probe.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_window_restoration_enabled_for_probe(enabled: bool) -> bool {
    RESTORATION_ENABLED.replace(enabled)
}

/// Debug-only completion of the next-turn layout step without installing an app delegate.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn apply_restored_layout_for_probe(view: &TerminalView) {
    apply_restored_layout(view);
}

/// Debug-only execution of the shipped one-shot restored-pane start.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn start_restored_view_for_probe(view: &TerminalView) {
    start_restored_view(view);
}

/// Debug-only launch-side-table observability for close-before-start regression tests.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn restored_pending_counts_for_probe() -> (usize, usize, usize) {
    (
        RESTORED_STARTS.with_borrow(Vec::len),
        RESTORED_CWDS.with_borrow(Vec::len),
        RESTORED_LAYOUTS.with_borrow(Vec::len),
    )
}

/// Debug-only observation of real per-window invalidation calls. Taking also resets it,
/// which keeps independent mutation assertions deterministic in one AppKit process.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn take_window_restoration_invalidations_for_probe() -> usize {
    RESTORATION_INVALIDATIONS.replace(0)
}

/// Debug-only access to the shipped invalidation gate.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn invalidate_window_restoration_for_probe(window: &NSWindow) {
    invalidate_window_restoration(window);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn invalidate_restoration_for_update_relaunch_for_probe() {
    invalidate_restoration_for_update_relaunch();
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
    use super::{
        APPLE_PRESS_AND_HOLD_ENABLED, AppDelegate, HoverOwnerKey, HoverOwnerUpdate,
        INITIAL_WINDOW_SCHEDULED, InitialWindowSchedule, LAUNCH_CONTEXT, LaunchContext,
        QUIT_ALWAYS_KEEPS_WINDOWS, RESTORATION_ENABLED, RESTORATION_FINISHED,
        deep_link_request_available, deep_link_target_available, hover_owner_update,
        initial_window_schedule, restoration_identifier, restoration_session_allowed,
        restoration_slot, sync_quit_restoration_policy_in, tab_id_from_open_url,
        terminal_keyboard_defaults,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    use block2::RcBlock;
    use objc2::{AnyThread, ClassType, ProtocolType, msg_send, runtime::AnyObject, sel};
    use objc2_app_kit::{NSWindow, NSWindowRestoration};
    use objc2_foundation::{
        NSDictionary, NSError, NSKeyedArchiver, NSNumber, NSString, NSUserDefaults,
    };

    fn hover_key(window: usize, tab: crate::tab_model::TabId, pane: usize) -> HoverOwnerKey {
        HoverOwnerKey {
            window,
            tab: Some(tab),
            pane,
        }
    }

    #[test]
    fn hover_owner_transition_matrix_preserves_single_pointer_ownership() {
        let mut tabs = crate::tab_model::TabOrder::new();
        let tab = tabs.push_selected();
        let other_tab = tabs.push_selected();
        let first = hover_key(1, tab, 10);
        let sibling = hover_key(1, tab, 11);
        let other_window = hover_key(2, other_tab, 20);
        let cases = [
            (
                "first positive claim",
                None,
                1,
                Some(tab),
                Some(first),
                HoverOwnerUpdate::Set(Some(first)),
            ),
            (
                "repeated claim by the owner",
                Some(first),
                1,
                Some(tab),
                Some(first),
                HoverOwnerUpdate::Keep,
            ),
            (
                "pointer moves to a sibling split",
                Some(first),
                1,
                Some(tab),
                Some(sibling),
                HoverOwnerUpdate::Set(Some(sibling)),
            ),
            (
                "pointer moves to another window",
                Some(first),
                2,
                Some(other_tab),
                Some(other_window),
                HoverOwnerUpdate::Set(Some(other_window)),
            ),
            (
                "owning window clears its hover",
                Some(first),
                1,
                Some(tab),
                None,
                HoverOwnerUpdate::Set(None),
            ),
            (
                "foreign window cannot clear the owner",
                Some(first),
                2,
                Some(other_tab),
                None,
                HoverOwnerUpdate::Keep,
            ),
            (
                "empty registry ignores redundant clear",
                None,
                1,
                Some(tab),
                None,
                HoverOwnerUpdate::Keep,
            ),
        ];

        for (name, current, caller_window, caller_tab, next, expected) in cases {
            assert_eq!(
                hover_owner_update(current, caller_window, caller_tab, next),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn hidden_custom_tab_pump_cannot_clear_selected_tabs_hover() {
        let mut tabs = crate::tab_model::TabOrder::new();
        let selected_tab = tabs.push_selected();
        let hidden_tab = tabs.push_selected();
        let selected = hover_key(1, selected_tab, 10);

        assert_eq!(
            hover_owner_update(Some(selected), 1, Some(hidden_tab), None),
            HoverOwnerUpdate::Keep,
            "the hidden tab's 20 Hz pump has no authority over another tab in the same window"
        );
        assert_eq!(
            hover_owner_update(Some(selected), 1, Some(selected_tab), None),
            HoverOwnerUpdate::Set(None),
            "the selected tab must still clear immediately when Command is released"
        );
    }

    #[test]
    fn terminal_keyboard_defaults_disable_press_and_hold_without_persisting_it() {
        let suite = NSString::from_str("dev.metalterm.tests.keyboard-defaults");
        let defaults = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite))
            .expect("isolated user-defaults suite");
        let registration = terminal_keyboard_defaults();
        // SAFETY: terminal_keyboard_defaults owns NSString keys and NSNumber values.
        unsafe { defaults.registerDefaults(&registration) };
        let key = NSString::from_str(APPLE_PRESS_AND_HOLD_ENABLED);
        assert!(defaults.objectForKey(&key).is_some());
        assert!(!defaults.boolForKey(&key));
        assert!(
            defaults
                .persistentDomainForName(&suite)
                .is_none_or(|domain| domain.objectForKey(&key).is_none())
        );
    }

    #[test]
    fn restore_setting_owns_only_its_app_domain_quit_override() {
        let suite = NSString::from_str("dev.metalterm.tests.quit-restoration");
        let defaults = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite))
            .expect("isolated user-defaults suite");
        let key = NSString::from_str(QUIT_ALWAYS_KEEPS_WINDOWS);
        let unrelated = NSString::from_str("MetaltermUnrelatedRestorationProbe");
        defaults.removePersistentDomainForName(&suite);
        defaults.setBool_forKey(true, &unrelated);

        // Registration defaults simulate macOS's lower-priority global preference. It
        // must not fool the app-domain check into skipping our own persistent override.
        let inherited_true = NSNumber::new_bool(true);
        let registration = NSDictionary::from_slices(&[&*key], &[&inherited_true as &AnyObject]);
        unsafe { defaults.registerDefaults(&registration) };
        assert!(defaults.boolForKey(&key));
        assert!(
            defaults
                .persistentDomainForName(&suite)
                .is_none_or(|domain| domain.objectForKey(&key).is_none())
        );

        sync_quit_restoration_policy_in(&defaults, &suite, true);
        sync_quit_restoration_policy_in(&defaults, &suite, true);
        assert!(defaults.boolForKey(&key));
        assert!(defaults.boolForKey(&unrelated));
        assert!(
            defaults
                .persistentDomainForName(&suite)
                .is_some_and(|domain| domain.objectForKey(&key).is_some())
        );

        sync_quit_restoration_policy_in(&defaults, &suite, false);
        sync_quit_restoration_policy_in(&defaults, &suite, false);
        assert!(defaults.boolForKey(&unrelated));
        assert!(
            defaults
                .persistentDomainForName(&suite)
                .is_none_or(|domain| domain.objectForKey(&key).is_none())
        );
        defaults.removePersistentDomainForName(&suite);
    }

    #[test]
    fn a_cold_service_launch_gets_a_full_turn_before_home_fallback() {
        let service = LaunchContext {
            is_default: false,
            from_notification: false,
        };
        assert_eq!(
            initial_window_schedule(service, false, false, false, true),
            InitialWindowSchedule::AfterServiceTurn
        );
        assert_eq!(
            initial_window_schedule(service, true, false, false, true),
            InitialWindowSchedule::None,
            "a provider that opened its exact-directory window must suppress Home"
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
        for schedule in [
            initial_window_schedule(ordinary, false, false, false, true),
            initial_window_schedule(external, false, true, false, true),
            initial_window_schedule(external, false, false, false, false),
            initial_window_schedule(notification, false, false, false, true),
            initial_window_schedule(external, false, false, true, true),
        ] {
            assert_eq!(schedule, InitialWindowSchedule::NextTurn);
        }
    }

    #[test]
    fn a_refused_saved_state_falls_back_to_one_home_window() {
        let saved_state = LaunchContext {
            is_default: false,
            from_notification: false,
        };
        assert_eq!(
            initial_window_schedule(saved_state, false, false, false, true),
            InitialWindowSchedule::AfterServiceTurn
        );
        assert_eq!(
            initial_window_schedule(saved_state, true, false, false, true),
            InitialWindowSchedule::None
        );
    }

    #[test]
    fn an_unrecognized_saved_state_cannot_leave_the_app_windowless() {
        let non_default = LaunchContext {
            is_default: false,
            from_notification: false,
        };
        assert_eq!(
            initial_window_schedule(non_default, false, false, false, true),
            InitialWindowSchedule::AfterServiceTurn,
            "an archive rejected before the class callback still gets a guarded Home"
        );
    }

    #[test]
    fn restoration_is_suppressed_for_internal_and_bring_up_launches() {
        for is_bundled in [false, true] {
            for has_mt_override in [false, true] {
                for restarting in [false, true] {
                    assert_eq!(
                        restoration_session_allowed(is_bundled, has_mt_override, restarting),
                        is_bundled && !has_mt_override && !restarting,
                        "bundled={is_bundled}, override={has_mt_override}, restarting={restarting}"
                    );
                }
            }
        }
    }

    #[test]
    fn every_launch_reason_has_a_deterministic_fallback_schedule() {
        for is_default in [false, true] {
            for from_notification in [false, true] {
                for has_terminal in [false, true] {
                    for bring_up in [false, true] {
                        for restarting in [false, true] {
                            for is_bundled in [false, true] {
                                let actual = initial_window_schedule(
                                    LaunchContext {
                                        is_default,
                                        from_notification,
                                    },
                                    has_terminal,
                                    bring_up,
                                    restarting,
                                    is_bundled,
                                );
                                let expected = if has_terminal {
                                    InitialWindowSchedule::None
                                } else if is_default
                                    || from_notification
                                    || bring_up
                                    || restarting
                                    || !is_bundled
                                {
                                    InitialWindowSchedule::NextTurn
                                } else {
                                    InitialWindowSchedule::AfterServiceTurn
                                };
                                assert_eq!(
                                    actual, expected,
                                    "default={is_default}, notification={from_notification}, terminal={has_terminal}, bring_up={bring_up}, restarting={restarting}, bundled={is_bundled}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn terminal_restoration_identifiers_are_canonical_and_unique() {
        assert_eq!(restoration_identifier(0), "metalterm-terminal-0");
        assert_eq!(restoration_identifier(37), "metalterm-terminal-37");
        assert_eq!(restoration_slot("metalterm-terminal-0"), Some(0));
        assert_eq!(restoration_slot("metalterm-terminal-37"), Some(37));
        assert_eq!(restoration_slot("metalterm-terminal-037"), None);
        assert_eq!(
            restoration_slot("metalterm-terminal-4294967295"),
            Some(u32::MAX)
        );
        assert_eq!(restoration_slot("metalterm-terminal-4294967296"), None);
        assert_eq!(restoration_slot("metalterm-terminal--1"), None);
        assert_eq!(restoration_slot("metalterm-terminal-+1"), None);
        assert_eq!(restoration_slot("metalterm-terminal-1x"), None);
        assert_eq!(restoration_slot("metalterm-settings-appkit"), None);
        assert_eq!(restoration_slot("other-window-0"), None);
    }

    #[test]
    fn restoration_class_explicitly_conforms_and_exports_the_required_callbacks() {
        let class = AppDelegate::class();
        let protocol = <dyn NSWindowRestoration>::protocol().expect("NSWindowRestoration");
        assert!(class.conforms_to(protocol));
        assert!(
            class
                .class_method(sel!(restoreWindowWithIdentifier:state:completionHandler:))
                .is_some()
        );
        assert!(
            class
                .instance_method(sel!(applicationSupportsSecureRestorableState:))
                .is_some()
        );
        assert!(
            class
                .instance_method(sel!(applicationDidFinishRestoringWindows:))
                .is_some()
        );
        assert!(
            class
                .instance_method(sel!(startRestoredDisplayLink:))
                .is_some()
        );
        assert!(class.instance_method(sel!(application:openURLs:)).is_some());
    }

    #[test]
    fn deep_links_never_resurrect_closed_windows_or_cross_modal_ui() {
        assert!(deep_link_request_available(false));
        assert!(!deep_link_request_available(true));
        assert!(deep_link_target_available(true, false));
        assert!(!deep_link_target_available(false, false));
        assert!(!deep_link_target_available(true, true));
        assert!(!deep_link_target_available(false, true));
    }

    #[test]
    fn open_url_rejects_oversized_input_before_the_strict_decoder() {
        let canonical = NSString::from_str("metalterm://tab/0000000000001234");
        assert_eq!(tab_id_from_open_url(&canonical).unwrap().raw(), 0x1234);
        let oversized = NSString::from_str(&format!("metalterm://tab/{}", "a".repeat(1024 * 1024)));
        assert_eq!(tab_id_from_open_url(&oversized), None);
    }

    #[test]
    fn disabled_restoration_completes_once_with_nil_and_builds_nothing() {
        RESTORATION_ENABLED.set(false);
        RESTORATION_FINISHED.set(true);
        INITIAL_WINDOW_SCHEDULED.set(false);
        LAUNCH_CONTEXT.set(None);

        let calls = Rc::new(Cell::new(0usize));
        let saw_nil = Rc::new(Cell::new(false));
        let callback_calls = Rc::clone(&calls);
        let callback_saw_nil = Rc::clone(&saw_nil);
        let completion = RcBlock::new(move |window: *mut NSWindow, error: *mut NSError| {
            callback_calls.set(callback_calls.get() + 1);
            callback_saw_nil.set(window.is_null() && error.is_null());
        });
        let identifier = NSString::from_str("metalterm-terminal-0");
        let state = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);

        let _: () = unsafe {
            msg_send![
                AppDelegate::class(),
                restoreWindowWithIdentifier: &*identifier,
                state: &*state,
                completionHandler: &*completion
            ]
        };

        assert_eq!(calls.get(), 1, "completion must be invoked exactly once");
        assert!(
            saw_nil.get(),
            "off must refuse the archived window with nil"
        );
        assert!(!INITIAL_WINDOW_SCHEDULED.get());
    }
}
