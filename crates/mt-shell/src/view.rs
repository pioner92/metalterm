//! The terminal surface: a plain `NSView` backed by a `CAMetalLayer`.
//!
//! Not `MTKView` — we need manual control over drawable acquisition and present timing.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSCursor, NSDragOperation, NSDraggingInfo, NSEvent, NSEventModifierFlags,
    NSEventPhase, NSEventType, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardType,
    NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF,
    NSSplitView, NSTextInputClient, NSTextInputContextKeyboardSelectionDidChangeNotification,
    NSView, NSWindow, NSWindowDidChangeScreenNotification, NSWindowOrderingMode, NSWindowStyleMask,
    NSWorkspace, NSWorkspaceScreensDidWakeNotification,
};
use objc2_core_graphics::{
    CGColor, CGColorSpace, CGEventSource, CGEventSourceStateID, kCGColorSpaceSRGB,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotFound, NSNotification, NSNotificationCenter, NSObject,
    NSObjectNSDelayedPerforming, NSPoint, NSRange, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize,
    NSString,
};
use objc2_metal::MTLDevice;
use objc2_quartz_core::{
    CAFrameRateRange, CALayer, CAMetalDisplayLink, CAMetalDisplayLinkDelegate,
    CAMetalDisplayLinkUpdate, CAMetalLayer, CATransaction, kCAGravityTopLeft,
};

use mt_gpu::grid::TITLEBAR_POINTS;
use mt_gpu::{
    Button, DRAWABLE_FORMAT, MouseEvent, MouseModifiers, Renderer, SecondaryClickAction,
    SelectionMove,
};

use crate::keys::{self, Modifiers};
use crate::pasteboard::{self, PromptPaste};

/// Identity token for the one KVO registration a terminal view owns. It is never
/// dereferenced; KVO only round-trips it to distinguish observations.
static CONTENT_LAYOUT_CONTEXT: u8 = 0;

fn content_layout_context() -> *mut c_void {
    std::ptr::addr_of!(CONTENT_LAYOUT_CONTEXT).cast_mut().cast()
}

fn window_appearance_is_current(applied: Option<(usize, bool)>, window: usize, dark: bool) -> bool {
    applied == Some((window, dark))
}

/// Posts a desktop notification a program asked for with `OSC 9` or `OSC 777` (J9).
///
/// **Three ways this does nothing, all of them by design.**
///
/// * **The app is not bundled.** `UNUserNotificationCenter.currentNotificationCenter` is
///   documented to raise for a process with no bundle identifier, and every test binary in
///   this repository is exactly that. The guard is therefore not defensive tidiness — it is
///   what keeps `cargo xtask gate` from raising an Objective-C exception in `appkit`, and it
///   is why no test here ever fires a real banner.
/// * **The user has not granted permission.** The authorization request is fired once, and
///   whether it is granted is Notification Centre's business; a refused request means the
///   `add` below is dropped by the system. Nothing is retried and nothing is reported —
///   a terminal that nagged about notification permission because a build script rang
///   would be worse than one that stays quiet.
/// * **The post fails.** The completion handler is `None`, so an error is discarded. There
///   is no user-visible recovery from "the banner did not appear", and the alternative is
///   printing at a terminal the user is reading.
fn post_desktop_notification(notification: &mt_core::Notification) {
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
        UNUserNotificationCenter,
    };
    // No bundle identifier, no notification centre — see the doc comment. This is the one
    // check that must come before touching the framework at all.
    if objc2_foundation::NSBundle::mainBundle()
        .bundleIdentifier()
        .is_none()
    {
        return;
    }
    let centre = UNUserNotificationCenter::currentNotificationCenter();
    centre.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
        &block2::RcBlock::new(
            |_granted: objc2::runtime::Bool, _err: *mut objc2_foundation::NSError| {},
        ),
    );
    let content = UNMutableNotificationContent::new();
    // `OSC 9` carries no title of its own, so the app's name stands in rather than an
    // empty line: a banner with a blank title reads as a system message, not as ours.
    let title = if notification.title.is_empty() {
        "Metal Terminal"
    } else {
        &notification.title
    };
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(&notification.body));
    // A fresh identifier per post: reusing one *replaces* the banner already on screen,
    // which would silently collapse two finished builds into one.
    let identifier = NSString::from_str(&format!(
        "mt-osc-notification-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let request =
        UNNotificationRequest::requestWithIdentifier_content_trigger(&identifier, &content, None);
    centre.addNotificationRequest_withCompletionHandler(&request, None);
}

use crate::split::PaneSplitView;

const SELECTION_DRAG_THRESHOLD_POINTS: f64 = 3.0;

/// Hardware key codes are stable at the CoreGraphics boundary and distinguish the two
/// Option keys where `NSEventModifierFlags::Option` deliberately does not.
const LEFT_OPTION_KEY_CODE: u16 = 0x3a;
const RIGHT_OPTION_KEY_CODE: u16 = 0x3d;

/// Resolved away from settings and input-source lookups before a key reaches the hot path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum EffectiveOptionMode {
    Native,
    /// Historical US behaviour: terminal Alt except for the five US dead keys.
    LegacyUs,
    Esc,
}

/// `MT_SPLIT_TEST` has already fired. Process-wide, because the pane a split creates is
/// another `TerminalView` that reads the same environment.
static SPLIT_TEST_FIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Monotonic pane identity for Ghostty-compatible previous/next navigation. View-tree
/// order changes when a pane is split in place; creation order does not.
static NEXT_PANE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// Hardware-event timestamp carried across AppKit's synchronous `keyDown:` →
    /// `insertText:` bridge. Thread-local rather than per-view: both callbacks are main
    /// thread only, and an opt-in diagnostic must not permanently enlarge every pane.
    static KEY_EVENT_TIMESTAMP: Cell<Option<f64>> = const { Cell::new(None) };
    static LATENCY_AUTORUN_POSTED: Cell<usize> = const { Cell::new(0) };
    static LATENCY_AUTORUN_DELETIONS: Cell<usize> = const { Cell::new(0) };
    static LATENCY_AUTORUN_SUGGESTIONS_SEEN: Cell<usize> = const { Cell::new(0) };
}

static LATENCY_AUTORUN_KEYS: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
static LATENCY_AUTORUN_DELAY_SECONDS: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
static LATENCY_AUTORUN_EDITING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Grid lines per wheel notch. Three is the platform convention and what every other
/// terminal on this machine does.
pub(crate) const SCROLL_LINES_PER_NOTCH: f64 = 3.0;

/// Autoscroll at the very edge, in grid lines per second. Slow on purpose: this is the
/// rate at which the user is *reading* the line they mean to stop on.
const AUTOSCROLL_MIN_LINES: f64 = 3.0;
/// Autoscroll at full tilt. A line and a half per frame at 60 Hz — fast enough to cross a
/// screenful in under a second, slow enough that the text is still text going past.
const AUTOSCROLL_MAX_LINES: f64 = 90.0;
/// How far past the edge, in points, reaches full tilt.
const AUTOSCROLL_FULL_TILT_POINTS: f64 = 120.0;

#[derive(Clone, Copy)]
struct SelectionOrigin {
    point: [f64; 2],
    target: SelectionTarget,
}

#[derive(Clone, Copy)]
enum SelectionTarget {
    Grid((u16, u16)),
    Dock { boundary: usize, revision: u64 },
}

/// The message a panic carried, from the payload `catch_unwind` hands back.
///
/// `panic!` produces a `&'static str` for a literal and a `String` once it formats
/// arguments; anything else is a `panic_any` and only its type is knowable here.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        s
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s
    } else {
        "<non-string panic payload>"
    }
}

/// Panics and Objective-C exceptions [`guard`] has swallowed since the process started.
///
/// `guard` keeps the app alive through a bug at the ObjC boundary, which is also what
/// makes such a bug invisible: nothing crashes, and a test that only looks at the view
/// tree afterwards sees one that looks right. This counter is what makes it visible, and
/// `tests/pane_lifecycle.rs` asserts it stays at zero — so the next regression in a
/// guarded callback fails a test rather than someone's terminal.
static GUARD_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`GUARD_FAILURES`]. Zero is the only healthy value.
pub fn guard_failures() -> u64 {
    GUARD_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
}

/// One thing [`guard`] swallowed.
#[derive(Clone, Debug)]
pub struct GuardFailure {
    /// The callback name `guard` was given, e.g. `"viewDidMoveToWindow"`.
    pub what: &'static str,
    /// `"panic"`, or `"objc"` for an Objective-C exception.
    pub kind: &'static str,
    /// The panic payload, or the exception's class, name and reason.
    pub message: String,
}

/// Detail for the failures [`GUARD_FAILURES`] counts, up to a cap.
///
/// The count stays the authority and this is only the detail: recording stops at the cap,
/// so a callback raising once a frame cannot grow this without bound. A reader that watches
/// the count rise by more than it drained is looking at a capped buffer, not at fewer
/// failures, and has to say so rather than report the smaller number.
const GUARD_LOG_CAP: usize = 64;
static GUARD_LOG: std::sync::Mutex<Vec<GuardFailure>> = std::sync::Mutex::new(Vec::new());

/// Takes the recorded detail and leaves the count alone, so [`guard_failures`] still reads
/// the true total afterwards.
pub fn drain_guard_failures() -> Vec<GuardFailure> {
    match GUARD_LOG.lock() {
        Ok(mut log) => std::mem::take(&mut log),
        // A panic while the log was held must not hide what else went wrong.
        Err(poisoned) => std::mem::take(&mut poisoned.into_inner()),
    }
}

fn record_guard_failure(what: &'static str, kind: &'static str, message: String) {
    GUARD_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut log) = GUARD_LOG.lock()
        && log.len() < GUARD_LOG_CAP
    {
        log.push(GuardFailure {
            what,
            kind,
            message,
        });
    }
}

/// Wraps a closure so nothing can unwind across the Objective-C boundary (spec §6).
/// A panic here is a bug, but tearing down the ObjC runtime mid-callback turns a bug
/// into an unexplainable crash.
///
/// Both kinds of unwind are caught, and the Objective-C one is caught *inside* the Rust
/// one deliberately. An `NSException` is not a Rust panic, so `catch_unwind` cannot
/// handle it: it reaches `__rust_foreign_exception`, which aborts and takes the name and
/// reason with it. Two `⌘D` crash reports looked exactly like that — a complete stack
/// ending in `abort`, and nothing whatsoever about the cause. `objc2::exception::catch`
/// still holds the exception, so the reason gets printed.
///
/// Swallowing an AppKit exception is not as good as never raising one: it unwinds out of
/// the middle of an AppKit method and leaves whatever that method was updating half-done.
/// It is still the better of the two outcomes available here — the alternative is not "no
/// exception", it is losing every pane in the process. The raise is the bug to fix; this
/// is the net under it, and it says so out loud.
///
/// The payload is logged, not just the callback name: swallowing the message is what
/// turns "a bug" into "an unexplainable bug". The default panic hook has already
/// printed the location and, when `RUST_BACKTRACE` is set, the trace.
/// [`guard`], but with the fallback spelled out instead of taken from `Default`.
///
/// `Default` is the right answer for most returns — `false` for "did not handle it",
/// `None` for "nothing here" — and the wrong one wherever zero is a meaningful value. An
/// `NSSplitView` constraint callback is the case that forced this: `f64::default()` is
/// 0.0, and answering 0.0 to `constrainMaxCoordinate:` collapses the pane the user is
/// dragging. The honest fallback there is AppKit's own proposal, which only the caller
/// knows.
///
/// Implemented through `guard` rather than beside it so there is one catch, one log and
/// one counter: `Option<T>` defaults to `None`, and `None` is exactly "the closure did not
/// return".
pub(crate) fn guard_with<T>(what: &'static str, fallback: T, f: impl FnOnce() -> T) -> T {
    guard(what, || Some(f())).unwrap_or(fallback)
}

pub(crate) fn guard<T: Default>(what: &'static str, f: impl FnOnce() -> T) -> T {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        objc2::exception::catch(std::panic::AssertUnwindSafe(f))
    }));
    match caught {
        Ok(Ok(v)) => v,
        // `None` is `@throw nil`, which AppKit does not do — but it is representable.
        Ok(Err(exception)) => {
            let message = match &exception {
                Some(exception) => format!("{exception:?}"),
                None => "@throw nil".to_owned(),
            };
            eprintln!("mt-shell: Objective-C exception in {what}: {message}");
            record_guard_failure(what, "objc", message);
            T::default()
        }
        Err(payload) => {
            let message = panic_message(payload.as_ref()).to_owned();
            eprintln!("mt-shell: panic in {what}, swallowed at the ObjC boundary: {message}");
            record_guard_failure(what, "panic", message);
            T::default()
        }
    }
}

pub struct Ivars {
    /// Stable for the NSView lifetime so AppKit and the renderer always address the same
    /// presentation identity across custom-tab suspension and restoration.
    layer: RefCell<Retained<CAMetalLayer>>,
    renderer: RefCell<Renderer>,
    pane_sequence: u64,
    /// Display-link timestamp of the previous frame, for `dt`.
    last_timestamp: Cell<f64>,
    /// Set once the layer has a non-zero drawable size.
    sized: Cell<bool>,
    /// Whether an unselected custom tab is held at a 1x1 drawable with no display source.
    drawable_suspended: Cell<bool>,
    /// Bounded state for retiring full-size drawable-pool entries after a custom tab
    /// becomes inactive. The existing display source owns every drawable acquisition.
    drawable_retirement: Cell<lifecycle::SuspendedDrawableRetirement>,
    /// Identity of the currently retained display source. A new generation prevents an
    /// update queued by a replaced source from consuming the successor's retirement.
    display_link_generation: Cell<u64>,
    #[cfg(debug_assertions)]
    retirement_total_attempts: Cell<u64>,
    #[cfg(debug_assertions)]
    pending_retirement_pump_callbacks: Cell<u64>,
    /// Set before teardown invalidates callbacks and closes the PTY. Retained closed
    /// NSWindows keep their view hierarchy, so `window().is_some()` is not a liveness test.
    runtime_torn_down: Cell<bool>,
    /// Packed `0xRRGGBBAA` currently on the layer's `backgroundColor`, so
    /// [`TerminalView::sync_layer_background`] can skip the common no-change case.
    layer_bg: Cell<Option<u32>>,
    link: RefCell<Option<Retained<CAMetalDisplayLink>>>,
    /// CoreGraphics display identifier resolved from the `NSScreen` that owned the layer
    /// when `link` was created. A pane can move between two existing windows without
    /// either window posting `NSWindowDidChangeScreenNotification`, so the view-move edge
    /// compares this identity before deciding whether its display-bound clock is stale.
    display_link_display: Cell<u32>,
    /// Coalesces zero-delay restarts while Core Animation republishes the stable layer.
    display_link_resume_armed: Cell<bool>,
    /// One-shot liveness check for a display link recreated on a restored tab layer.
    display_link_verify_armed: Cell<bool>,
    /// Remembers that an occluded live window still owes exactly one liveness check.
    /// No selector is scheduled while hidden; the next visibility edge consumes it.
    display_link_verify_on_visibility: Cell<bool>,
    display_link_verify_ticks: Cell<u64>,
    /// Debug-only observer accounting. Production panes pay no storage or branch for the
    /// lifecycle assertions that use these counters.
    #[cfg(debug_assertions)]
    display_link_rebinds: Cell<u64>,
    #[cfg(debug_assertions)]
    display_link_verifications: Cell<u64>,
    #[cfg(debug_assertions)]
    screen_change_notifications: Cell<u64>,
    #[cfg(debug_assertions)]
    screen_wake_notifications: Cell<u64>,
    /// Lets offscreen AppKit/PTY tests exercise focus reporting without activating the
    /// test process or stealing keyboard focus from the developer's foreground app.
    #[cfg(debug_assertions)]
    window_key_override: Cell<Option<bool>>,
    #[cfg(debug_assertions)]
    window_visible_override: Cell<Option<bool>>,
    /// Deterministic display identity for lifecycle tests on single-display hosts.
    #[cfg(debug_assertions)]
    window_display_override: Cell<Option<u32>>,
    /// The drag took the link down and owes it back. Distinguishes that from the link
    /// simply not existing yet, which is the state every view starts in.
    link_down_for_resize: Cell<bool>,
    /// Frames actually submitted, versus display-link callbacks received. The gap is
    /// the pacer doing its job.
    ticks: Cell<u64>,
    submitted: Cell<u64>,
    first_timestamp: Cell<f64>,
    steady_first_timestamp: Cell<f64>,
    steady_ticks: Cell<u64>,
    /// Display-link intervals longer than 1.5 nominal frames after startup warm-up.
    long_intervals: Cell<u64>,
    max_interval: Cell<f64>,
    /// Wall-clock start of a bring-up run. The display-link timestamp cannot be used:
    /// it stays 0 if no callback ever arrives.
    start_wall: Cell<f64>,
    /// `MT_RUN_SECONDS=n` quits after n seconds and prints the frame report. Bring-up
    /// and CI only — there is no way to reach it from the UI.
    run_seconds: Option<f64>,
    /// `MT_FORCE_ACTIVE=1` keeps the pacer in Active regardless of key/occlusion state,
    /// so the render path can be measured from a shell where the window never becomes
    /// frontmost. Bring-up only.
    force_active: bool,
    /// `MT_SCROLL_TEST=<lines per second>[@<seconds>]` drags the viewport continuously, so
    /// the frame report can answer "does a scroll hold the display's rate?" without a hand
    /// on the trackpad. The optional `@` holds the drag off until that far into the run,
    /// which is the only way to scroll *after* a TUI the shell launched has exited.
    /// Bring-up only, like the flags above.
    scroll_test: Option<(f64, f64)>,
    /// `MT_SELECT_TEST=<points past the edge>` opens a selection mid-grid and parks a
    /// synthetic pointer that far outside it, so the autoscroll pump can be exercised
    /// through the entry point a real drag uses. Negative walks back through history,
    /// positive walks forward. Bring-up only, exactly like `MT_SCROLL_TEST`: a pointer
    /// drag is otherwise unreachable without driving the mouse.
    select_test: Option<f64>,
    select_test_armed: Cell<bool>,
    /// `MT_RESIZE_TEST=<dw>,<dh>` changes the window's content size once, after warm-up,
    /// so what a rewrap does to a selection can be read off a headless run. Measured from
    /// the view's own bounds in points, so `0,<dh>` holds the column count exactly — and
    /// the column count is the whole of whether anything rewraps. A bare `<dh>` means
    /// `0,<dh>`.
    resize_test: Option<(f64, f64)>,
    resize_test_armed: Cell<bool>,
    /// `MT_SPLIT_TEST=1` splits this pane to the right once the run is warmed up, so the
    /// `⌘D` geometry change can be measured with a frame already in the layer.
    split_test: bool,
    /// `MT_LOG_LONG=1` prints when each over-long display interval happened, so a
    /// cumulative `long` count can be told apart from drops spread through the run.
    log_long: bool,
    model_pump_started: Cell<bool>,
    /// Short main-runloop polling armed only while accepted PTY input is awaiting its
    /// usual local echo. This avoids a whole display interval without an idle timer.
    input_poll_armed: Cell<bool>,
    input_poll_attempts: Cell<u8>,
    latency_autorun_armed: Cell<bool>,
    /// A close has been handed to the run loop and has not run yet, so the frames and
    /// pumps between now and then do not queue a second one.
    exit_close_scheduled: Cell<bool>,
    /// The child died before this session ever started, and the pane is staying (W2-29
    /// Part B). Latched, because the question is how old the session was *when its child
    /// died* and this is asked again on every pump: without it the window would keep
    /// itself for exactly the grace period and then close anyway. Measured — the app ran
    /// 3.0 s and quit.
    kept_for_failed_start: Cell<bool>,
    /// `window.opacity`, mirrored out of the renderer because `isOpaque` is asked on
    /// AppKit's schedule and must not borrow a `RefCell` the frame may already hold.
    window_opacity: Cell<f64>,
    /// Last AppKit appearance applied to the window this pane belongs to. The traffic lights
    /// and titlebar host inherit this appearance, while the Metal surface follows
    /// `Renderer::theme`; caching keeps unrelated broadcasts from causing titlebar relayouts.
    window_appearance: Cell<Option<(usize, bool)>>,
    /// The pointer-down location and cell, retained until the gesture becomes a drag.
    selection_origin: Cell<Option<SelectionOrigin>>,
    /// A validated live-input click, recomputed on release before any bytes are sent.
    prompt_click: Cell<Option<mt_gpu::PromptClickCandidate>>,
    /// Presses reported to the child that have not been matched by a release yet.
    release_owed: RefCell<ReleaseOwed>,
    selection_dragging: Cell<bool>,
    /// A thumb drag is live, carrying the device-pixel offset between the original
    /// click and the thumb's top edge at that moment — so the thumb tracks the pointer
    /// by the same delta it was grabbed at, rather than snapping its top under the
    /// cursor. `None` outside a drag.
    rail_dragging: Cell<Option<f64>>,
    /// Where the pointer is while a selection drag is held outside the grid, in device
    /// pixels. `Some` is the whole of "autoscroll is running": the frame loop reads it,
    /// works out how far past the edge that is, and scrolls by that much of a second.
    ///
    /// The *position* is kept rather than a rate, because a drag that stops moving still
    /// has to keep scrolling — there are no more `mouseDragged:` events to recompute one
    /// from, and the pointer standing still 200 points below the window is the user
    /// asking for exactly that.
    autoscroll_from: Cell<Option<[f64; 2]>>,
    /// Sub-line remainder of a scroll gesture. A trackpad delivers fractions of a line
    /// at a time; dropping them would make slow scrolling do nothing at all.
    scroll_carry: Cell<f64>,
    /// Owner of the fractional carry: 0 terminal history, 1 mouse protocol, 2 alternate
    /// scroll. Remainders never cross a mode transition and become another consumer's
    /// first event.
    scroll_carry_owner: Cell<u8>,
    /// Last policy applied to `NSWindow.acceptsMouseMovedEvents`. DECSET 1003 can toggle
    /// it from PTY output, so it is checked by the model pump but written to AppKit only
    /// on an edge.
    mouse_moved_enabled: Cell<Option<bool>>,
    /// Last text-cursor ownership registered with AppKit. Cursor rectangles are rebuilt
    /// on ownership or layout changes; ordinary frames and pointer samples do no work.
    text_cursor_policy: Cell<Option<TextCursorPolicy>>,
    /// Last rate asked of the display link, so a move between screens is reported once
    /// rather than on every focus and occlusion change.
    last_refresh: Cell<f32>,
    /// The window whose `contentLayoutRect` this pane observes. Weak because the window
    /// already retains its content view; a strong edge back would keep both alive.
    observed_layout_window: RefCell<Option<Weak<NSWindow>>>,
    /// Last inset applied to the renderer. `contentLayoutRect` also changes during an
    /// ordinary window resize, where `setFrameSize:` already did the work; comparing the
    /// derived inset keeps that KVO traffic off the drawable-resize path.
    system_top_inset: Cell<f64>,
    /// The composition in progress, if an input method has one open. The renderer shows
    /// it as a transient overlay at the same caret used by the candidate window.
    marked_text: RefCell<String>,
    marked_selection: Cell<NSRange>,
    /// Effective settings, resolved against the active keyboard layout. The key path
    /// reads these cells only; layout and settings lookups happen on change callbacks.
    left_option_mode: Cell<EffectiveOptionMode>,
    right_option_mode: Cell<EffectiveOptionMode>,
    /// Whether the current input source has a Latin/ASCII letter layer. This disambiguates
    /// Dvorak's logical punctuation from ASCII punctuation emitted by a non-Latin layout.
    /// Sampled beside the Option policy on input-source changes, never per ordinary key.
    ascii_shortcut_layout: Cell<bool>,
    /// The title this pane last handed to `setTitle:`, so an unchanged one costs a string
    /// compare instead of an AppKit call. `None` while another pane holds the keyboard:
    /// the window is then wearing *its* title, and a cache kept across that would skip the
    /// call that takes the title back.
    last_title: RefCell<Option<String>>,
    /// Whether this pane has put the pointing-hand cursor up. AppKit has no "which cursor
    /// did I set" to ask, and this sits on the pointer-motion path: without the cache every
    /// sample under a held ⌘ would be another `NSCursor` call.
    link_cursor: Cell<bool>,
    /// What `⌘⇧↩` took away to give this pane the whole tab: every divider position on the
    /// way up to the content view, innermost split first. `Some` *is* "this pane is
    /// maximized" — a separate flag is what falls out of step with the positions.
    maximized: RefCell<Option<Vec<SavedSplit>>>,
}

/// A pane's chrome as [`crate::split::PaneSplitView`] needs it: the divider it draws has
/// to match the band the panes paint, in the palette the panes are painted in.
#[derive(Clone, Copy)]
pub struct PaneChrome {
    /// The band the pane actually paints, in points. `chrome_top` is device pixels and
    /// carries the interface-scale setting; `TITLEBAR_POINTS` does not.
    pub band_points: f64,
    /// Cell dimensions in points — divider minimums are measured in columns or rows
    /// according to their axis.
    pub cell_width_points: f64,
    pub cell_height_points: f64,
    /// Reserved chrome below the grid, in points. A horizontal minimum adds this and the
    /// header to its usable rows rather than counting chrome as terminal content.
    pub bottom_points: f64,
    /// The live palette, not `default_theme()`: settings can change it.
    pub theme: mt_core::Theme,
}

/// One read of every geometry boundary a window resize crosses.
///
/// AppKit sizes the view in points, `CAMetalLayer` owns device pixels, `GridLayout`
/// turns those pixels into cells, and the session passes those cells to the PTY. The
/// window E2E suite compares all four after vertical, horizontal and live resizes; a
/// pane merely surviving the callback is not evidence that these values agree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResizeSnapshot {
    pub bounds_points: [f64; 2],
    pub backing_scale: f64,
    pub drawable_pixels: [f64; 2],
    pub viewport_pixels: [f64; 2],
    pub chrome_top_pixels: f64,
    pub header_controls_visible: bool,
    pub reflow_settling: bool,
    pub grid: (u16, u16),
    pub session_grid: Option<(u16, u16)>,
    pub alternate: bool,
    pub scrollback: usize,
    pub view_offset: usize,
    pub cursor: Option<(u16, u16)>,
    /// Renderer-owned fractional viewport position, in terminal rows.
    pub scroll_position: f64,
    /// Pixel origin of the buffer content. A scroll must move this while the clip band
    /// stays fixed; the inverse is the "viewport edge cuts text" regression.
    pub content_origin_pixels: f64,
    pub feed_clip_pixels: [f64; 2],
    pub cell_height_pixels: f64,
    pub anchor_blank_pixels: f64,
    pub submitted_frames: u64,
    pub display_ticks: u64,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate, and this type
    // has no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTTerminalView"]
    #[ivars = Ivars]
    pub struct TerminalView;

    impl TerminalView {
        /// Deliberately not wrapped in `guard` (#59). There is no fallback: the only
        /// value that could be returned is the layer this line produces, so a catch would
        /// have nothing to return but the call that just failed. The body is a clone of an
        /// ivar and cannot fail on its own.
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            self.ivars().layer.borrow().clone().into_super()
        }

        /// A constant, so `guard` would only add a catch around `true` (#59).
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(resumeDisplayLinkAfterTabActivation))]
        fn resume_display_link_after_tab_activation(&self) {
            guard("resumeDisplayLinkAfterTabActivation", || {
                if !self.ivars().display_link_resume_armed.replace(false) {
                    return;
                }
                if self.window().is_none() {
                    return;
                }
                if !self.ivars().drawable_suspended.get()
                    && !self.ivars().runtime_torn_down.get()
                    && crate::window_background::is_selected_tab_view(self)
                    && self.ivars().link.borrow().is_none()
                    && !self.inLiveResize()
                    && !self.ivars().link_down_for_resize.get()
                {
                    self.start_display_link();
                    self.set_display_link_paused(false);
                    self.arm_display_link_activation_verifier();
                }
            });
        }

        #[unsafe(method(verifyDisplayLinkAfterTabActivation))]
        fn verify_display_link_after_tab_activation(&self) {
            guard("verifyDisplayLinkAfterTabActivation", || {
                let iv = self.ivars();
                if !iv.display_link_verify_armed.replace(false)
                    || iv.drawable_suspended.get()
                    || !crate::window_background::is_selected_tab_view(self)
                {
                    return;
                }
                let Some(window) = self.window() else {
                    return;
                };
                if iv.runtime_torn_down.get()
                    || self.inLiveResize()
                    || iv.link_down_for_resize.get()
                {
                    return;
                }
                if !self.window_visible_for_presentation(&window) {
                    // Occlusion is not teardown: a live window can merely sit behind
                    // another terminal window. Its ordinary pacer is already marked
                    // occluded by sync_window_state, so stop this one-shot verifier
                    // without destroying the source that the visibility edge will wake.
                    // Most importantly, do not rearm a 20 Hz polling loop here. Preserve
                    // one bit of debt so the next visibility edge verifies this same
                    // source instead of assuming that mere residency proves liveness.
                    iv.display_link_verify_on_visibility.set(true);
                    return;
                }
                // A callback proves that the layer-to-display binding is live even when
                // the renderer intentionally has no frame debt (for example while the
                // shell is idle or synchronized output is active). Check visibility
                // first, however: an update already queued before orderOut must not leave
                // an occluded window owning a periodic source.
                if iv.ticks.get() > iv.display_link_verify_ticks.get() {
                    return;
                }
                // A CAMetalDisplayLink created before the restored layer acquired a
                // display can remain permanently silent. At this point Core Animation
                // has had a full commit interval; rebuild only that dead source, seed a
                // drawable synchronously, and return to the ordinary paced path.
                self.invalidate_display_link();
                CATransaction::flush();
                let restored = self.present_custom_tab_restore_frame();
                self.start_display_link();
                self.set_display_link_paused(false);
                if !restored {
                    // The restored layer may still miss its first surface for more
                    // than one Core Animation commit. Keep the liveness check armed
                    // until one restore attempt actually submits; hiding the tab clears
                    // the latch, so no retry survives outside this activation.
                    self.arm_display_link_activation_verifier();
                }
            });
        }

        /// `window.opacity` (`R9e-06`). The comment this replaced said "window
        /// transparency is a setting, default off, by design: translucency makes
        /// the compositor blend the whole window every frame and gives back a meaningful
        /// slice of the latency win" — and that reason still holds, so it is the
        /// **default** rather than the rule: at 100 % this answers `true` exactly as it
        /// always did and the compositor blends nothing. Below it, the user has asked for
        /// the blend.
        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            window_is_opaque(self.ivars().window_opacity.get())
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            guard_with("becomeFirstResponder", false, || {
                let became: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
                if became
                    && let Some(window) = self.window()
                {
                    crate::app::invalidate_window_restoration(&window);
                }
                became
            })
        }

        /// Native text-selection cursor for the terminal grid and the complete editable
        /// dock band, including its blank tail. AppKit owns the tracking; no permanent
        /// `mouseMoved:` hit-test is added to the input path.
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            guard("resetCursorRects", || {
                let renderer = self.ivars().renderer.borrow();
                let policy = text_cursor_policy(
                    renderer.overlay_has_focus(),
                    renderer.input_dock_active(),
                    renderer.mouse_tracking_active(),
                );
                self.ivars().text_cursor_policy.set(Some(policy));
                let layout = *renderer.layout();
                drop(renderer);
                let bounds = self.bounds();
                let ibeam = NSCursor::IBeamCursor();
                if policy.grid {
                    self.addCursorRect_cursor(
                        device_rect_in_view(
                            bounds.size.height,
                            layout.scale,
                            [
                                layout.pad_x,
                                layout.pad_y,
                                f64::from(layout.cols) * layout.cell_w,
                                f64::from(layout.rows) * layout.cell_h,
                            ],
                        ),
                        &ibeam,
                    );
                }
                if policy.dock {
                    let (top, height) = layout.card_band();
                    self.addCursorRect_cursor(
                        device_rect_in_view(
                            bounds.size.height,
                            layout.scale,
                            [0.0, top, layout.viewport[0], height],
                        ),
                        &ibeam,
                    );
                }
            });
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            guard_with("resignFirstResponder", false, || {
                // Focus loss ends a physical repeat series even if macOS never delivers
                // the matching keyUp: (for example while switching tabs or applications).
                self.clear_text_input_repeat();
                // The matching mouseUp may arrive after a tab/window transition. It must
                // not commit a cursor move armed in a responder that no longer owns input.
                self.ivars().prompt_click.set(None);
                unsafe { msg_send![super(self), resignFirstResponder] }
            })
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            guard("keyDown:", || {
                // An open panel owns the keyboard, and it owns it *before* the input
                // method does. Routing through the IME first would hand a plain letter
                // to `insertText:`, which writes to the pty — and that would break the
                // one thing `esc` promises: that leaving the palette is a no-op on the
                // session, which the design requires.
                //
                // An unhandled chord closed the panel and belongs to the session,
                // so `on_overlay_key` returning false falls through to the normal path.
                if self.ivars().renderer.borrow().overlay_has_focus() {
                    // The overlay is a distinct text surface. A terminal repeat series
                    // must not survive a mouse-opened panel or be replayed when it closes.
                    self.clear_text_input_repeat();
                    let handled = self.on_overlay_key(event);
                    // A key can have closed the panel — `esc`, `⏎`, an unhandled chord.
                    self.sync_mouse_moved_events();
                    if handled {
                        return;
                    }
                }
                // Text keys go to the input method first, so a Japanese or Chinese
                // source can compose. Editing keys never do: an input source must not
                // get the chance to swallow Return or an arrow, and this module already
                // has the right encoding for them.
                let option_mode = self.option_mode_for_event(event);
                if mt_core::latency::enabled() {
                    KEY_EVENT_TIMESTAMP.set(Some(event.timestamp()));
                }
                if self.route_through_input_method(event, option_mode) {
                    // A synchronous `insertText:` has already consumed the timestamp.
                    // If the IME only advanced an unfinished composition, discard the
                    // unused value so a later programmatic/asynchronous insertion cannot
                    // be attributed to this key.
                    KEY_EVENT_TIMESTAMP.take();
                    return;
                }
                // A non-text editing key never enters `insertText:`. Do not let its
                // diagnostic timestamp leak into a later programmatic/IME insertion.
                KEY_EVENT_TIMESTAMP.take();
                self.on_key(event, option_mode);
            });
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            guard("keyUp:", || {
                self.clear_text_input_repeat_key(event.keyCode());
                // Preserve NSView's existing key-up behaviour. The terminal does not yet
                // advertise Kitty release events; this callback owns only repeat-cache
                // lifetime until that separate host-input capability is implemented.
                let _: () = unsafe { msg_send![super(self), keyUp: event] };
            });
        }

        #[unsafe(method(pollInputEcho))]
        fn poll_input_echo(&self) {
            guard("pollInputEcho", || self.on_input_echo_poll());
        }

        #[unsafe(method(postLatencyProbeKey))]
        fn post_latency_probe_key(&self) {
            guard("postLatencyProbeKey", || self.on_latency_probe_key_timer());
        }

    }

    /// The protocol the input method talks to.
    ///
    /// Declared as a conformance rather than as loose methods: `NSTextInputContext`
    /// checks `conformsToProtocol:`, so a class that merely responds to the selectors
    /// is not offered a composition at all.
    ///
    /// `insertText:` is where a committed composition arrives — one call with the
    /// finished text, however many keystrokes went into it — and
    /// `firstRectForCharacterRange:` is what puts the candidate window under the caret
    /// instead of in the corner of the screen.
    unsafe impl NSTextInputClient for TerminalView {
        /// Wrapped because it borrows (#59): a `RefCell` already borrowed elsewhere on
        /// this callback's stack panics, and this one is called by AppKit at times the
        /// input path does not choose. `false` — "nothing is being composed" — is the safe
        /// answer: it ends a composition rather than leaving the input method waiting on
        /// preedit text this view can no longer describe.
        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            guard_with("hasMarkedText", false, || {
                !self.ivars().marked_text.borrow().is_empty()
            })
        }

        /// Same borrow, same reasoning as `hasMarkedText`. The fallback is the range this
        /// method itself uses for "there is no marked text" — `NSNotFound`, which is what
        /// `NSTextInputClient` documents for it. `NSRange::default()` would be `{0, 0}`,
        /// a *valid* empty range at the start, and that is a different claim (#59).
        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            guard_with("markedRange", NSRange::new(NSNotFound as usize, 0), || {
                let len = self.ivars().marked_text.borrow().chars().count();
                if len == 0 {
                    NSRange::new(NSNotFound as usize, 0)
                } else {
                    NSRange::new(0, len)
                }
            })
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            self.ivars().marked_selection.get()
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(
            &self,
            string: &AnyObject,
            selected: NSRange,
            _replacement: NSRange,
        ) {
            guard("setMarkedText:", || {
                self.note_text_input_composition();
                let text = text_of(string);
                *self.ivars().marked_text.borrow_mut() = text.clone();
                self.ivars().marked_selection.set(if text.is_empty() {
                    NSRange::new(NSNotFound as usize, 0)
                } else {
                    selected
                });
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .set_preedit(&text, current_time());
            });
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            guard("unmarkText", || {
                self.note_text_input_composition();
                self.ivars().marked_text.borrow_mut().clear();
                self.ivars()
                    .marked_selection
                    .set(NSRange::new(NSNotFound as usize, 0));
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .set_preedit("", current_time());
            });
        }

        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, _replacement: NSRange) {
            guard("insertText:", || {
                // Mark the callback before any conversion or renderer borrow can fail.
                // If guard catches such a failure, the enclosing repeat transaction must
                // fail closed rather than replaying an older committed character.
                self.note_text_input_callback();
                self.ivars().marked_text.borrow_mut().clear();
                self.ivars()
                    .marked_selection
                    .set(NSRange::new(NSNotFound as usize, 0));
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .set_preedit("", current_time());
                let text = text_of(string);
                // Record even an empty callback: AppKit did answer this event, so a
                // previous committed character must not be replayed as a fallback.
                if text.is_empty() {
                    self.note_text_input_commit(text);
                    return;
                }
                let now = current_time();
                let event_timestamp = KEY_EVENT_TIMESTAMP.take().unwrap_or(now);
                // The renderer/PTY write itself is non-reentrant. Record the exact commit
                // before scheduling selectors or beeping through AppKit, either of which
                // may turn the responder lifecycle.
                let (accepted, audible) = self.write_text_input(&text, event_timestamp);
                self.note_text_input_commit(text);
                self.finish_text_input_write(accepted, audible);
            });
        }

        /// A constant empty array, so there is nothing for `guard` to catch (#59).
        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSString>> {
            // The terminal draws one plain, underlined preedit run; attributed variants
            // are intentionally not advertised.
            NSArray::new()
        }

        /// Returns `None` unconditionally, so `guard` would wrap a constant (#59).
        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(
            &self,
            _range: NSRange,
            _actual: *mut NSRange,
        ) -> Option<Retained<AnyObject>> {
            None
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, _point: NSPoint) -> usize {
            NSNotFound as usize
        }

        /// Where the input method should put its candidate window: at the caret, in
        /// screen coordinates.
        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect_for_range(&self, _range: NSRange, _actual: *mut NSRange) -> NSRect {
            guard("firstRectForCharacterRange:", || {
                let iv = self.ivars();
                let rect = {
                    let renderer = iv.renderer.borrow();
                    let layout = renderer.layout();
                    let scale = layout.scale.max(1.0);
                    let [x, y, width, height] = renderer.input_method_rect();
                    NSRect::new(
                        NSPoint::new(x / scale, y / scale),
                        NSSize::new(width / scale, height / scale),
                    )
                };
                // The grid's y runs down from the top; AppKit's runs up from the bottom.
                let height = self.bounds().size.height;
                let flipped = NSRect::new(
                    NSPoint::new(rect.origin.x, height - rect.origin.y - rect.size.height),
                    rect.size,
                );
                let in_window = self.convertRect_toView(flipped, None);
                match self.window() {
                    Some(window) => window.convertRectToScreen(in_window),
                    None => in_window,
                }
            })
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command_by_selector(&self, _selector: objc2::runtime::Sel) {
            // Editing keys never reach the input method (see `key_down`), so anything
            // arriving here is a command we have already handled or do not want.
        }
    }

    impl TerminalView {

        /// A native menu built only for the tracking session that asked for it.
        ///
        /// There is no menu ivar, cache or observer: an idle pane owns no extra Objective-C
        /// objects and no frame or model-pump path knows this feature exists. `menuForEvent:` is
        /// also the AppKit path used by Control-click, keyboard context-menu requests and
        /// Accessibility, so those entry points inherit the same receiving-pane targeting.
        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _event: &NSEvent) -> Option<Retained<NSMenu>> {
            guard_with("menuForEvent:", None, || {
                // An alternate-screen TUI, or a child that requested mouse reporting, keeps the
                // secondary button. AppKit may ask for a menu before delivering Control-click's
                // mouseDown:, so this gate has to live here as well as in rightMouseDown:.
                let (can_copy, can_accept_paste) = {
                    let renderer = self.ivars().renderer.borrow();
                    if renderer.secondary_click_action() != SecondaryClickAction::OpenNativeMenu {
                        return None;
                    }
                    (
                        renderer.has_copy_selection(),
                        renderer.can_accept_terminal_input(),
                    )
                };
                let state = crate::menu::TerminalContextState {
                    can_copy,
                    can_paste: can_accept_paste
                        && pasteboard::can_prompt_paste(&NSPasteboard::generalPasteboard()),
                };
                Some(crate::menu::terminal_context_menu(self.mtm(), self, state))
            })
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("mouseDown:", || {
                let location = self.event_grid_location(event);
                let point = location.point;
                let cell = location.cell;
                let iv = self.ivars();
                iv.prompt_click.set(None);
                // An open panel takes the pointer as well as the keyboard. Outside it,
                // the click dismisses — the design's click-through.
                if iv.renderer.borrow().overlay_has_focus() {
                    let action = iv
                        .renderer
                        .borrow_mut()
                        .overlay_click(
                            location.device.unwrap_or_else(|| self.device_point(point)),
                            current_time(),
                        );
                    if let Some(action) = action {
                        self.perform_shell_action(action);
                    }
                    self.flush_setting_change();
                    self.sync_mouse_moved_events();
                    return;
                }
                // The header is otherwise a drag surface. Check the gear before that
                // branch so it remains a real control rather than an icon that starts a
                // window drag. Settings itself is application-wide, so this follows the
                // same shell action used by the command palette and application menu.
                if iv.renderer.borrow().settings_button_hit_test(
                    location.device.unwrap_or_else(|| self.device_point(point)),
                ) {
                    self.perform_shell_action(mt_gpu::ShellAction::OpenSettings);
                    return;
                }
                let has_header = iv.renderer.borrow().layout().chrome_top > 0.0;
                if has_header && titlebar_contains_y(self.bounds().size.height, point.y) {
                    iv.selection_origin.set(None);
                    iv.selection_dragging.set(false);
                    iv.autoscroll_from.set(None);
                    iv.rail_dragging.set(None);
                    if let Some(window) = self.window() {
                        window.performWindowDragWithEvent(event);
                    }
                    return;
                }
                // The scroll rail's thumb — checked before the child gets a shot at the
                // press (`report_mouse` below), the same priority `overlay_has_focus`
                // gets above: a UI element of ours drawn on top of the grid must not
                // leak clicks through to a program that cannot see it and has no way to
                // decline. `rail_hit_test` works even while the rail is currently faded
                // out — see its own doc comment — so this has to run unconditionally,
                // not only when something is visibly there to click.
                let device = location.device.unwrap_or_else(|| self.device_point(point));
                if iv.renderer.borrow().rail_hit_test(device) {
                    let mut renderer = iv.renderer.borrow_mut();
                    let thumb_top = renderer.rail_thumb_rect().map_or(device[1], |(_, y, _, _)| y);
                    let now = current_time();
                    renderer.rail_begin_drag(now);
                    drop(renderer);
                    iv.rail_dragging.set(Some(device[1] - thumb_top));
                    iv.selection_origin.set(None);
                    iv.selection_dragging.set(false);
                    iv.autoscroll_from.set(None);
                    return;
                }
                let prompt_click = prompt_click_armed(event.clickCount(), event.modifierFlags())
                    .then(|| {
                        iv.renderer
                            .borrow()
                            .prompt_click_candidate_at(device, cell)
                    })
                    .flatten();
                iv.prompt_click.set(prompt_click);
                let now = current_time();
                // The dock is a terminal-owned input surface drawn over the grid's
                // reserved band. Route it before mouse reporting so a drag that begins
                // there can never leak a synthetic press into the child underneath.
                let (dock_character, dock_boundary, dock_revision) = {
                    let renderer = iv.renderer.borrow();
                    (
                        renderer.dock_text_index_at(device),
                        renderer.dock_caret_boundary_at(device),
                        renderer.dock_pointer_revision(),
                    )
                };
                if let (Some(boundary), Some(revision)) = (dock_boundary, dock_revision) {
                    iv.selection_origin.set(Some(SelectionOrigin {
                        point: [point.x, point.y],
                        target: SelectionTarget::Dock { boundary, revision },
                    }));
                    let clicks = event.clickCount();
                    let mut renderer = iv.renderer.borrow_mut();
                    match clicks % 3 {
                        2 if dock_character
                            .is_some_and(|index| renderer.select_dock_word(index, now)) =>
                        {
                            iv.selection_dragging.set(true);
                        }
                        0 if clicks >= 3 => {
                            renderer.select_dock_line(now);
                            iv.selection_dragging.set(true);
                        }
                        _ => {
                            renderer.clear_selection(now);
                            iv.selection_dragging.set(false);
                        }
                    }
                    return;
                }
                // Command-click belongs to Metalterm even when a full-screen child has
                // enabled mouse reporting. The underline is our promise that the target
                // is openable, so let it outrank the synthetic terminal press.
                if self.window().is_some_and(|window| {
                    link_interaction_armed(event.modifierFlags(), window.isKeyWindow())
                })
                    && let Some(cell) = cell
                    && let Some(target) = iv.renderer.borrow_mut().link_target(cell)
                {
                    open_target(&target);
                    return;
                }
                // Like Ghostty and native text views, Shift-click keeps the original
                // fixed edge and moves only its active edge. Do this before mouse
                // reporting: a child that has captured the mouse must not steal the
                // gesture that edits Metalterm's already-visible selection. Once Shift
                // owns the gesture, AppKit continuing a nearby clickCount sequence must
                // not unexpectedly replace that selection with a fresh word or line;
                // without an existing selection the ordinary multi-click path below is
                // still unchanged.
                let clicks = event.clickCount();
                if event
                        .modifierFlags()
                        .contains(NSEventModifierFlags::Shift)
                    && let Some(cell) = cell
                    && iv
                        .renderer
                        .borrow_mut()
                        .extend_selection_to(cell, now)
                {
                    iv.selection_origin
                        .set(selection_origin_at([point.x, point.y], Some(cell)));
                    // The edge already moved on mouse-down. Marking the local gesture
                    // active lets a held press continue extending and autoscroll without
                    // leaking motion or an orphan release to a mouse-reporting child.
                    iv.selection_dragging.set(true);
                    iv.autoscroll_from.set(None);
                    return;
                }
                // A program running the mouse owns the pointer: reporting the press and
                // also starting a selection would have the terminal fighting it.
                //
                // The origin is remembered even so. Under button-only tracking (1000
                // without 1002 or 1003) the child asked for presses and releases but not
                // motion, so `mouseDragged:` hands the drag back to local selection — and
                // a selection needs somewhere to have started. Under 1002 or 1003 the
                // drag report normally succeeds and this is never read; the exception is a
                // coordinate the legacy encoding cannot express — past column or row 222
                // without 1006 — which `mouse::encode` refuses, and where the child was
                // getting no drag report anyway. `mouseUp:` clears it either way.
                if let Some(cell) = cell
                    && iv.renderer.borrow_mut().report_mouse(
                        MouseEvent::Press,
                        button_of(event),
                        cell,
                        location.pixel,
                        modifiers_of(event),
                        now,
                    )
                {
                    iv.prompt_click.set(None);
                    iv.release_owed
                        .borrow_mut()
                        .mark_pressed(button_of(event), cell);
                    iv.selection_origin
                        .set(selection_origin_at([point.x, point.y], Some(cell)));
                    return;
                }
                iv.selection_origin
                    .set(selection_origin_at([point.x, point.y], cell));
                // A second or third click on the same spot takes a word or the line, and
                // sets the granularity every later drag extends by. `clickCount` keeps
                // counting past three, so the modulo makes a fourth click start over —
                // which is what every other terminal does and what the hand expects.
                let mut renderer = iv.renderer.borrow_mut();
                match (cell, clicks % 3) {
                    (Some(cell), 2) => {
                        renderer.select_word(cell, now);
                        iv.selection_dragging.set(true);
                        return;
                    }
                    (Some(cell), 0) if clicks >= 3 => {
                        renderer.select_line(cell, now);
                        iv.selection_dragging.set(true);
                        return;
                    }
                    _ => {}
                }
                iv.selection_dragging.set(false);
                renderer.clear_selection(now);
            });
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            guard("mouseDragged:", || {
                let iv = self.ivars();
                let location = self.event_grid_location(event);
                let point = location.point;
                let cell = location.cell;
                if iv.selection_origin.get().is_some_and(|origin| {
                    selection_drag_started(origin.point, [point.x, point.y])
                }) {
                    iv.prompt_click.set(None);
                }
                // A thumb drag owns the gesture exclusively — it neither reports to a
                // child program nor falls through to selection, the same way a
                // selection drag already in progress does not restart as a fresh one.
                if let Some(offset) = iv.rail_dragging.get() {
                    let device = location.device.unwrap_or_else(|| self.device_point(point));
                    iv.renderer
                        .borrow_mut()
                        .rail_drag_to(device[1] - offset, current_time());
                    return;
                }
                if let Some(origin) = iv.selection_origin.get()
                    && let SelectionTarget::Dock { boundary, revision } = origin.target
                {
                    if !iv.selection_dragging.get()
                        && !selection_drag_started(origin.point, [point.x, point.y])
                    {
                        return;
                    }
                    let now = current_time();
                    let mut renderer = iv.renderer.borrow_mut();
                    if renderer.dock_pointer_revision() != Some(revision) {
                        renderer.clear_dock_selection(now);
                        return;
                    }
                    if !iv.selection_dragging.replace(true)
                        && !renderer.begin_dock_selection(boundary, now)
                    {
                        return;
                    }
                    if let Some(head) = renderer.dock_drag_boundary_at(
                        location.device.unwrap_or_else(|| self.device_point(point)),
                    ) {
                        renderer.update_dock_selection(head, now);
                    }
                    return;
                }
                // Whether the child took the drag, not whether it is running the mouse at
                // all: with 1000 alone it asked for presses and releases and never for
                // motion, so `report_mouse` declines and the drag is the terminal's own
                // again. Gating on `mouse_tracking_active()` made that case report
                // nothing and select nothing.
                if !iv.selection_dragging.get()
                    && let Some(cell) = cell
                {
                    let button = button_of(event);
                    let reported = iv.renderer.borrow_mut().report_mouse(
                        MouseEvent::Drag,
                        button,
                        cell,
                        location.pixel,
                        modifiers_of(event),
                        current_time(),
                    );
                    if reported {
                        // The button is still down and the child has now seen it here, so
                        // this is the cell a release owes it if the pointer leaves.
                        iv.release_owed.borrow_mut().note_drag(button, cell);
                        iv.autoscroll_from.set(None);
                        return;
                    }
                }
                let Some(origin) = iv.selection_origin.get() else {
                    return;
                };
                // Not gated on `cell` any more: a drag that has left the grid is exactly
                // the drag that has to autoscroll, and there is no cell out there.
                if !iv.selection_dragging.get()
                    && !selection_drag_started(origin.point, [point.x, point.y])
                {
                    return;
                }
                let now = current_time();
                let mut renderer = iv.renderer.borrow_mut();
                if !iv.selection_dragging.replace(true) {
                    let SelectionTarget::Grid(cell) = origin.target else {
                        return;
                    };
                    renderer.begin_selection(cell, now);
                }
                match cell {
                    Some(cell) => {
                        iv.autoscroll_from.set(None);
                        renderer.update_selection(cell, now);
                    }
                    // Past the edge: the frame loop takes it from here. Nothing is
                    // extended on this event — where the selection should reach depends on
                    // how far the view has scrolled by the time the frame runs.
                    None => iv.autoscroll_from.set(Some(self.device_point(point))),
                }
            });
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            guard("scrollWheel:", || {
                let iv = self.ivars();
                let raw = event.scrollingDeltaY();
                let precise = event.hasPreciseScrollingDeltas();
                let phase = event.phase();
                let momentum_phase = event.momentumPhase();
                let began = phase.contains(NSEventPhase::Began);
                let ended = phase.intersects(NSEventPhase::Ended | NSEventPhase::Cancelled)
                    || momentum_phase
                        .intersects(NSEventPhase::Ended | NSEventPhase::Cancelled);
                if raw == 0.0 && !(precise && (began || ended)) {
                    return;
                }

                // A panel scrolls its own list. The session behind it keeps its position,
                // which is the same promise `esc` makes about the caret.
                //
                // The find card is the exception, and for the same reason it draws no
                // scrim: the user is reading the matches behind it. It has nothing to
                // scroll of its own, so swallowing the wheel only froze the buffer they
                // were searching.
                let panel_owns_wheel = {
                    let renderer = iv.renderer.borrow();
                    renderer.overlay_has_focus()
                        && renderer.overlay_kind() != mt_gpu::OverlayKind::Find
                };
                if panel_owns_wheel {
                    iv.scroll_carry.set(0.0);
                    iv.scroll_carry_owner.set(0);
                    let lines = if precise {
                        raw / 16.0
                    } else {
                        raw * SCROLL_LINES_PER_NOTCH
                    };
                    iv.renderer
                        .borrow_mut()
                        .overlay_scroll(lines, current_time());
                    self.flush_setting_change();
                    return;
                }

                // A trackpad reports a distance the finger has already travelled, in
                // points; a wheel reports notches. The renderer preserves that distinction
                // while smoothing is enabled and applies the compatibility opt-out only
                // to terminal-owned scrollback below.
                let lines_delta = if precise {
                    let cell_h_points = {
                        let renderer = iv.renderer.borrow();
                        renderer.layout().cell_h / renderer.layout().scale.max(1.0)
                    };
                    raw / cell_h_points.max(1.0)
                } else {
                    raw * SCROLL_LINES_PER_NOTCH
                };

                // A program running the mouse gets the wheel as button 4/5 events, one
                // per whole line — that is what makes `less` scroll under the pointer
                // rather than the terminal scrolling history behind it. This is the only
                // path that needs whole lines, so it is the only one that accumulates:
                // gating the smooth path on a whole line is what made it step.
                if iv.renderer.borrow().mouse_tracking_active() {
                    if iv.scroll_carry_owner.replace(1) != 1 {
                        iv.scroll_carry.set(0.0);
                    }
                    let carried = iv.scroll_carry.get() + lines_delta;
                    let lines = carried.trunc();
                    iv.scroll_carry.set(carried - lines);
                    if lines == 0.0 {
                        return;
                    }
                    let location = self.event_grid_location(event);
                    let Some(cell) = location.cell else {
                        return;
                    };
                    let button = if lines > 0.0 {
                        Button::WheelUp
                    } else {
                        Button::WheelDown
                    };
                    let modifiers = modifiers_of(event);
                    let now = current_time();
                    let mut renderer = iv.renderer.borrow_mut();
                    for _ in 0..lines.abs() as u32 {
                        renderer.report_mouse(
                            MouseEvent::Wheel,
                            button,
                            cell,
                            location.pixel,
                            modifiers,
                            now,
                        );
                    }
                    return;
                }

                // DECSET 1007 gives a non-mouse-tracking alternate-screen application
                // cursor keys for wheel lines. Keep the same fractional carry as mouse
                // reports; a slow trackpad gesture must not vanish just because it has
                // not reached a whole row in one event.
                if iv.renderer.borrow().alternate_scroll_active() {
                    if iv.scroll_carry_owner.replace(2) != 2 {
                        iv.scroll_carry.set(0.0);
                    }
                    let carried = iv.scroll_carry.get() + lines_delta;
                    let lines = carried.trunc();
                    iv.scroll_carry.set(carried - lines);
                    if lines == 0.0 {
                        return;
                    }
                    let mut renderer = iv.renderer.borrow_mut();
                    let accepted = renderer
                        .alternate_scroll(lines > 0.0, lines.abs() as usize, current_time())
                        .unwrap_or(true);
                    if input_loss_is_audible(accepted, renderer.child_exited()) {
                        objc2_app_kit::NSBeep();
                    }
                    return;
                }

                iv.scroll_carry.set(0.0);
                iv.scroll_carry_owner.set(0);
                let now = current_time();
                let mut renderer = iv.renderer.borrow_mut();
                // `scroll_drag`/`scroll_glide` share `apply_scroll` with reflow and
                // output-driven adjustments, so its own `note_activity` can't be the
                // pointer's wake signal — the same reasoning as `Pacer::
                // input_last_activity`. This is the wheel/trackpad gesture itself, so
                // it gets the explicit call.
                // Positive deltaY is a push away from the user, which walks back through
                // history.
                // Apply the scrollback policy only after program-owned mouse and
                // alternate-screen routing have had their own unmodified event paths.
                renderer.scroll_input(
                    lines_delta,
                    event.timestamp(),
                    precise,
                    began,
                    ended,
                    now,
                );
            });
        }

        /// Only posted while a panel is open or ⌘ is held — see `sync_mouse_moved_events`.
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            guard("mouseMoved:", || {
                let tracks_motion = self.ivars().renderer.borrow().tracks_mouse_motion();
                let location = tracks_motion.then(|| self.event_grid_location(event));
                let point = location.as_ref().map_or_else(
                    || self.convertPoint_fromView(event.locationInWindow(), None),
                    |location| location.point,
                );
                let device = location
                    .as_ref()
                    .and_then(|location| location.device)
                    .unwrap_or_else(|| self.device_point(point));
                // The gear's tracking is deliberately independent of the terminal's own
                // mouse protocol: a header control must still answer while a program has
                // enabled pointer reporting for the grid below it.
                let hovered = self
                    .ivars()
                    .renderer
                    .borrow()
                    .settings_button_hit_test(device);
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .set_settings_button_hovered(hovered, current_time());
                // Gated now that ⌘ alone turns this stream on: a pointer crossing the grid
                // with no panel up has nothing to say to the panel's row highlight, and
                // `device_point` asks the window for its backing scale on every sample.
                if self.ivars().renderer.borrow().overlay_has_focus() {
                    self.ivars()
                        .renderer
                        .borrow_mut()
                        .overlay_pointer(Some(device), current_time());
                }
                let link_armed = link_hover_armed(event.modifierFlags());
                if let Some(location) = location.as_ref().filter(|location| location.device.is_some())
                {
                    self.sync_link_hover_cell(link_armed, location.cell);
                } else {
                    self.sync_link_hover(link_armed, Some(event.locationInWindow()));
                }
                if let Some(location) = location
                    && let Some(cell) = location.cell
                {
                    self.ivars().renderer.borrow_mut().report_mouse(
                        MouseEvent::Motion,
                        Button::Left,
                        cell,
                        location.pixel,
                        modifiers_of(event),
                        current_time(),
                    );
                }
            });
        }

        /// ⌘ going down **and coming back up**.
        ///
        /// The up edge is the whole reason this method exists: a hover armed on the way
        /// down and never disarmed leaves the underline lit under a pointer that no
        /// longer means anything by it, and the pointing hand with it.
        ///
        /// Down does not wait for the pointer to move either — `sync_link_hover` asks the
        /// system where it is — so holding ⌘ over a link lights it where the hand already
        /// is, which is how the affordance gets discovered at all.
        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            guard("flagsChanged:", || {
                // Passed on, not swallowed: nothing here consumes the event, and the rest
                // of the responder chain is welcome to it.
                let _: () = unsafe { msg_send![super(self), flagsChanged: event] };
                // Both halves come from `sync_mouse_moved_events`: the event stream and
                // the hover have to agree, and it is the one place that reads ⌘.
                self.sync_mouse_moved_events();
            });
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            guard("mouseUp:", || {
                let iv = self.ivars();
                let selection_was_dragging = iv.selection_dragging.get();
                let dock_revision = iv
                    .selection_origin
                    .get()
                    .and_then(|origin| match origin.target {
                        SelectionTarget::Dock { revision, .. } => Some(revision),
                        SelectionTarget::Grid(_) => None,
                    });
                // A rail drag was never reported to a child program (`mouseDown:`
                // returned before `report_mouse`), so its release is not either.
                if iv.rail_dragging.take().is_some() {
                    iv.renderer.borrow_mut().rail_end_drag(current_time());
                    return;
                }
                let button = button_of(event);
                let owed = iv.release_owed.borrow_mut().take_owed(button);
                // A press the child took owes it a release. The pointer may have left the
                // grid by now — over the titlebar, or off the window — and then there is
                // no cell under it; the press's own cell stands in rather than the report
                // being dropped and the button left down forever.
                let tracking_active = iv.renderer.borrow().mouse_tracking_active();
                if child_owns_mouse_release(
                    tracking_active,
                    iv.selection_dragging.get() || dock_revision.is_some(),
                    owed.is_some(),
                ) {
                    let location = self.event_grid_location(event);
                    if let Some(cell) = release_report_cell(location.cell, owed) {
                        iv.renderer.borrow_mut().report_mouse(
                            MouseEvent::Release,
                            button,
                            cell,
                            location.pixel,
                            modifiers_of(event),
                            current_time(),
                        );
                    }
                }
                if !iv.selection_dragging.get()
                    && owed.is_none()
                    && prompt_click_armed(event.clickCount(), event.modifierFlags())
                    && let Some(candidate) = iv.prompt_click.take()
                {
                    let location = self.event_grid_location(event);
                    let device = location
                        .device
                        .unwrap_or_else(|| self.device_point(location.point));
                    iv.renderer.borrow_mut().commit_prompt_click(
                        candidate,
                        device,
                        location.cell,
                        current_time(),
                    );
                } else {
                    iv.prompt_click.set(None);
                }
                if selection_was_dragging && let Some(revision) = dock_revision {
                    let mut renderer = iv.renderer.borrow_mut();
                    if renderer.dock_pointer_revision() == Some(revision) {
                        renderer.sync_dock_selection_head(current_time());
                    } else {
                        renderer.clear_dock_selection(current_time());
                    }
                }
                iv.selection_origin.set(None);
                iv.selection_dragging.set(false);
                // Mouse-up ends an autoscroll however far outside the window it finished.
                iv.autoscroll_from.set(None);
            });
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            guard("rightMouseDown:", || {
                // End the immutable borrow before either branch: mouse reporting takes a mutable
                // renderer borrow, while `super` re-enters `menuForEvent:` synchronously.
                let action = self.ivars().renderer.borrow().secondary_click_action();
                match action {
                    SecondaryClickAction::ReportToChild => {
                        self.report_button(event, MouseEvent::Press);
                    }
                    SecondaryClickAction::OpenNativeMenu => {
                        // NSView asks `menuForEvent:` and tracks the returned menu. Calling super
                        // is required for the native context-menu path.
                        let _: () = unsafe { msg_send![super(self), rightMouseDown: event] };
                    }
                    SecondaryClickAction::Ignore => {}
                }
            });
        }

        /// The matching release. Without it a program tracking button state sees the
        /// right button stuck down forever, which is worse than never reporting it.
        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            guard("rightMouseUp:", || self.report_button(event, MouseEvent::Release));
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            guard("rightMouseDragged:", || self.report_button(event, MouseEvent::Drag));
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            guard("otherMouseDown:", || self.report_button(event, MouseEvent::Press));
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            guard("otherMouseUp:", || self.report_button(event, MouseEvent::Release));
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // The whole body, not just `on_key` (#59). Deciding whether this pane claims
            // the chord borrows the renderer, and a panic in *that* half unwound straight
            // across the Objective-C boundary — the inner guard below only ever covered
            // the half that runs once the answer is already `true`.
            //
            // The fallback is the load-bearing part of this wrap: `guard` returns
            // `bool::default()`, which is `false`, and `false` is the only safe answer. It
            // means "this pane did not take the key", so AppKit carries the event on up the
            // responder chain. Returning `true` on a swallowed failure would claim a
            // keystroke that was then never acted on, and the key would silently do
            // nothing — a far worse failure than the chord falling through to the menu.
            guard("performKeyEquivalent:", || {
            let flags = event.modifierFlags();
            let mods = Modifiers {
                control: flags.contains(NSEventModifierFlags::Control),
                option: flags.contains(NSEventModifierFlags::Option),
                shift: flags.contains(NSEventModifierFlags::Shift),
                command: flags.contains(NSEventModifierFlags::Command),
            };
            let key_code = event.keyCode();
            let chars = event
                .charactersIgnoringModifiers()
                .map(|value| value.to_string())
                .unwrap_or_default();
            let layout_uses_ascii_letters = self.ivars().ascii_shortcut_layout.get();
            let handled = handles_key_equivalent_for_layout(
                key_code,
                &chars,
                mods,
                self.is_key_pane(),
                self.ivars().renderer.borrow().overlay_has_focus(),
                layout_uses_ascii_letters,
            );
            if handled {
                guard("performKeyEquivalent:on_key", || {
                    self.on_key(event, self.option_mode_for_event(event));
                });
                return true;
            }
            self.is_key_pane()
                && crate::menu::perform_layout_independent_key_equivalent(
                    event,
                    self,
                    layout_uses_ascii_letters,
                )
            })
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn view_did_change_backing_properties(&self) {
            guard("viewDidChangeBackingProperties", || {
                let _: () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
                self.resize_drawable();
            });
        }

        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value_for_key_path(
            &self,
            key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            change: Option<&AnyObject>,
            context: *mut c_void,
        ) {
            if context == content_layout_context() {
                guard("contentLayoutRect KVO", || {
                    let inset = self.current_system_top_inset();
                    if (inset - self.ivars().system_top_inset.get()).abs() > 1e-6 {
                        self.resize_drawable();
                    }
                });
                return;
            }
            unsafe {
                let _: () = msg_send![
                    super(self),
                    observeValueForKeyPath: key_path,
                    ofObject: object,
                    change: change,
                    context: context
                ];
            }
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            guard("setFrameSize:", || {
                let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
                self.resize_drawable();
            });
        }

        #[unsafe(method(viewWillStartLiveResize))]
        fn view_will_start_live_resize(&self) {
            guard("viewWillStartLiveResize", || {
                let _: () = unsafe { msg_send![super(self), viewWillStartLiveResize] };
                self.ivars().renderer.borrow_mut().set_live_resizing(true);
                self.cancel_display_link_activation_checks();
                // Suspend periodic frames while resize owns transactional presentation.
                self.invalidate_display_link();
                // Even an activation restart queued before this callback now belongs to
                // the resize transaction. Mark ownership unconditionally so that deferred
                // callback cannot create a competing source in the same run-loop turn.
                self.ivars().link_down_for_resize.set(true);
                self.ivars()
                    .layer
                    .borrow()
                    .setPresentsWithTransaction(true);
            });
        }

        #[unsafe(method(viewDidEndLiveResize))]
        fn view_did_end_live_resize(&self) {
            guard("viewDidEndLiveResize", || {
                let _: () = unsafe { msg_send![super(self), viewDidEndLiveResize] };
                let now = current_time();
                let mut renderer = self.ivars().renderer.borrow_mut();
                renderer.set_live_resizing(false);
                renderer.pacer.note_activity(now);
                drop(renderer);
                // Back to the pacer's asynchronous path: held on permanently,
                // `presentsWithTransaction` puts a main-thread wait on every frame,
                // which is what the design spends its latency budget avoiding.
                self.ivars().link_down_for_resize.set(false);
                self.ivars()
                    .layer
                    .borrow()
                    .setPresentsWithTransaction(false);
                if !self.ivars().drawable_suspended.get()
                    && crate::window_background::is_selected_tab_view(self)
                {
                    self.start_display_link();
                }
            });
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            guard("viewDidMoveToWindow", || {
                let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
                self.resize_drawable();
                // The window is new to this pane and knows nothing about the setting the
                // renderer already read out of the file.
                let (opacity, dark) = self
                    .ivars()
                    .renderer
                    .try_borrow()
                    .map_or((1.0, true), |renderer| {
                        (renderer.window_opacity(), renderer.theme.is_dark())
                    });
                self.sync_window_opacity(opacity);
                self.sync_window_appearance(dark);
                self.sync_resize_increments();
                self.observe_window();
                self.rebind_display_link_if_display_changed();
                // On the broadcast list for as long as it is on screen, so a settings
                // change made in another window reaches this terminal at once — and off it
                // the moment it is not. The list holds a strong reference, so registering
                // unconditionally meant a pane could be taken out of the window and put
                // straight back on the list by this very callback.
                if self.window().is_some() {
                    crate::app::register_view(self);
                } else {
                    // A pane leaving a window can be put back into another one —
                    // `close_pane` does exactly that with a split's survivor — and a hover
                    // left set would come back underlined, over a cursor cache still
                    // reading "pointing hand".
                    self.ivars().prompt_click.set(None);
                    self.clear_link_hover();
                    crate::app::unregister_view(self);
                }
            });
        }

        #[unsafe(method(windowStateChanged:))]
        fn window_state_changed(&self, _note: &NSNotification) {
            guard("windowStateChanged:", || {
                self.sync_window_state();
            });
        }

        #[unsafe(method(windowScreenChanged:))]
        fn window_screen_changed(&self, _note: &NSNotification) {
            guard("windowScreenChanged:", || {
                #[cfg(debug_assertions)]
                self.ivars().screen_change_notifications.set(
                    self.ivars().screen_change_notifications.get() + 1,
                );
                self.sync_window_state();
                self.rebind_display_link_if_display_changed();
            });
        }

        #[unsafe(method(screensDidWake:))]
        fn screens_did_wake(&self, _note: &NSNotification) {
            guard("screensDidWake:", || {
                #[cfg(debug_assertions)]
                self.ivars()
                    .screen_wake_notifications
                    .set(self.ivars().screen_wake_notifications.get() + 1);
                self.rebind_display_link();
            });
        }

        #[unsafe(method(keyboardInputSourceChanged:))]
        fn keyboard_input_source_changed(&self, _note: &NSNotification) {
            guard("keyboardInputSourceChanged:", || self.sync_option_policy());
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, note: &NSNotification) {
            guard("windowWillClose:", || {
                self.teardown_window_runtime();
                crate::app::unregister_view(self);
                if let Some(object) = note.object()
                    && let Some(window) = object.downcast_ref::<NSWindow>()
                {
                    crate::app::release_window(window.windowNumber());
                }
            });
        }

        /// Bring-up mode's deadline. Fired from a run-loop timer rather than the frame
        /// loop, because the display link stops delivering callbacks when the window is
        /// not on screen — which is exactly the case in a headless CI run.
        #[unsafe(method(bringUpDeadline))]
        fn bring_up_deadline(&self) {
            guard("bringUpDeadline", || {
                self.report_and_stop(current_time());
            });
        }

        #[unsafe(method(pumpSession))]
        fn pump_session(&self) {
            guard("pumpSession", || self.on_model_pump());
        }

        /// The Edit menu's two items. `⌘C` and `⌘V` are already handled in `keyDown:`;
        /// these exist so the menu entries are live rather than greyed out, which is what
        /// an item with an action nobody responds to becomes.
        #[unsafe(method(copy:))]
        fn menu_copy(&self, _sender: Option<&AnyObject>) {
            guard("copy:", || self.copy_selection());
        }

        #[unsafe(method(paste:))]
        fn menu_paste(&self, _sender: Option<&AnyObject>) {
            guard("paste:", || {
                if !self.paste_into_overlay() {
                    self.paste_clipboard();
                }
            });
        }

        /// Context-menu wording is deliberately "Clear Buffer", not "Reset Terminal": the
        /// existing `⌘K` action drops the primary screen and scrollback while preserving the
        /// prompt, whereas a real RIS reset also changes terminal protocols and modes.
        #[unsafe(method(clearBuffer:))]
        fn menu_clear_buffer(&self, _sender: Option<&AnyObject>) {
            guard("clearBuffer:", || {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .clear_screen(current_time());
            });
        }

        /// `Edit ▸ Select All` — every retained scrollback row and the occupied live
        /// screen, the same action as `⌘A` in `keyDown:`.
        #[unsafe(method(selectAll:))]
        fn menu_select_all(&self, _sender: Option<&AnyObject>) {
            guard("selectAll:", || self.select_all_buffer());
        }

        /// A constant, and that is the design rather than a shortcut (#59): there is no
        /// borrow to fail and nothing to catch, so `guard` would wrap an answer that
        /// cannot go wrong — and `NSDragOperation` has no `Default` for it to return.
        ///
        /// **`draggingUpdated:` is deliberately not implemented.** Without it AppKit
        /// reuses this answer for the rest of the session, so a drag held over the window
        /// costs this view nothing per pointer sample. With it, AppKit would call back on
        /// every sample *and* run a ~100 ms timer while the pointer stands still, because
        /// `wantsPeriodicDraggingUpdates` defaults to true. Ghostty leaves it out for the
        /// same reason.
        ///
        /// The type check Ghostty does do here is left out too. `registerForDraggedTypes:`
        /// is already the guarantee, and reading `draggingPasteboard` is a crossing into
        /// another process — this way the whole hover costs no IPC at all. If a type ever
        /// did slip through, `performDragOperation:` below finds nothing and answers false,
        /// which is the same thing the user would have seen.
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, _sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            NSDragOperation::Copy
        }

        /// The drop. Wrapped, unlike the above, because it borrows the renderer — but it
        /// is a discrete user action arriving where a paste does, so it is exactly as safe.
        ///
        /// It goes to the pane under the pointer, which is not necessarily the pane holding
        /// the keyboard. That is AppKit's routing and it is the right answer: you dropped
        /// on *that* pane.
        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            guard("performDragOperation:", || {
                self.insert_dropped(&sender.draggingPasteboard())
            })
        }

        /// `⌘W`, taken ahead of the window.
        ///
        /// The Window menu's Close item has no target, so the chord walks the responder
        /// chain — and the focused pane is the first thing on it. Without this method the
        /// walk carried straight on to `NSWindow`, which is why `⌘W` closed the whole
        /// window however many panes were in it. A pane that *is* the window's content
        /// hands the chord back, so the last `⌘W` closes the window down the same path it
        /// has always taken. The titlebar's close button is unaffected: it targets the
        /// window directly and never asks the responder chain; the window delegate routes
        /// that path through the same close coordinator.
        #[unsafe(method(performClose:))]
        fn perform_close(&self, sender: Option<&AnyObject>) {
            guard("performClose:", || {
                let _ = sender;
                crate::close::request_surface(self);
            });
        }

        /// The File menu's four split directions.
        ///
        /// All four items carry no target, so the responder chain brings them here — to the
        /// pane that has the keyboard. A menu item holding a particular view would split
        /// whichever pane happened to exist when the menu was built, and go on splitting
        /// that one after focus moved.
        #[unsafe(method(splitRight:))]
        fn menu_split_right(&self, _sender: Option<&AnyObject>) {
            guard("splitRight:", || {
                self.split_terminal(SplitAxis::Vertical, SplitSide::After)
            });
        }

        #[unsafe(method(splitLeft:))]
        fn menu_split_left(&self, _sender: Option<&AnyObject>) {
            guard("splitLeft:", || {
                self.split_terminal(SplitAxis::Vertical, SplitSide::Before)
            });
        }

        #[unsafe(method(splitDown:))]
        fn menu_split_down(&self, _sender: Option<&AnyObject>) {
            guard("splitDown:", || {
                self.split_terminal(SplitAxis::Horizontal, SplitSide::After)
            });
        }

        #[unsafe(method(splitUp:))]
        fn menu_split_up(&self, _sender: Option<&AnyObject>) {
            guard("splitUp:", || {
                self.split_terminal(SplitAxis::Horizontal, SplitSide::Before)
            });
        }

        /// `⌘⇧↩` and the Window menu's item, which is the same call the chord makes.
        #[unsafe(method(toggleMaximizePane:))]
        fn menu_toggle_maximize(&self, _sender: Option<&AnyObject>) {
            guard("toggleMaximizePane:", || self.toggle_maximized());
        }

        /// `⌥⌘W`: the whole tab, however many panes are in it.
        ///
        /// A tab *is* a window in AppKit, so this is the window's own close — and every
        /// pane in it observes `NSWindowWillCloseNotification`, so each one hangs up on
        /// its child through `teardown_window_runtime` on the way out. The close
        /// coordinator checks every pane first and presents at most one sheet.
        #[unsafe(method(closeTab:))]
        fn menu_close_tab(&self, _sender: Option<&AnyObject>) {
            guard("closeTab:", || {
                if let Some(window) = self.window() {
                    crate::close::request_tab(&window);
                }
            });
        }

        /// `⇧⌘W`: this window and every tab in its group.
        #[unsafe(method(closeWindow:))]
        fn menu_close_window(&self, _sender: Option<&AnyObject>) {
            guard("closeWindow:", || {
                if let Some(window) = self.window() {
                    crate::close::request_window_group(&window);
                }
            });
        }

        /// The Window menu's Select Previous/Next Split — `⌘[` and `⌘]`, which
        /// `claims_pane_chord` has answered from `keyDown:` since the split work. The
        /// methods exist so the two menu items are live rather than greyed out, the same
        /// reason `copy:` and `paste:` are here (`R9f-01`).
        #[unsafe(method(selectPreviousSplit:))]
        fn menu_select_previous_split(&self, _sender: Option<&AnyObject>) {
            guard("selectPreviousSplit:", || self.focus_pane(-1));
        }

        #[unsafe(method(selectNextSplit:))]
        fn menu_select_next_split(&self, _sender: Option<&AnyObject>) {
            guard("selectNextSplit:", || self.focus_pane(1));
        }

        /// `Select Split ▸ Left` / `▸ Right` — `⌥⌘←` and `⌥⌘→`, already claimed by
        /// `focus_direction`. Same call, so the menu and the chord cannot drift.
        #[unsafe(method(selectSplitLeft:))]
        fn menu_select_split_left(&self, _sender: Option<&AnyObject>) {
            guard("selectSplitLeft:", || {
                self.focus_pane_toward(FocusDirection::Left)
            });
        }

        #[unsafe(method(selectSplitRight:))]
        fn menu_select_split_right(&self, _sender: Option<&AnyObject>) {
            guard("selectSplitRight:", || {
                self.focus_pane_toward(FocusDirection::Right)
            });
        }

        #[unsafe(method(selectSplitAbove:))]
        fn menu_select_split_above(&self, _sender: Option<&AnyObject>) {
            guard("selectSplitAbove:", || {
                self.focus_pane_toward(FocusDirection::Up)
            });
        }

        #[unsafe(method(selectSplitBelow:))]
        fn menu_select_split_below(&self, _sender: Option<&AnyObject>) {
            guard("selectSplitBelow:", || {
                self.focus_pane_toward(FocusDirection::Down)
            });
        }

        /// `Resize Split ▸ Move Divider Left` / `Right` — `⌃⌘←` and `⌃⌘→`.
        ///
        /// New in `R9f-01`, and the menu is the only path: `⌃⌘` was spent on nothing in
        /// this app, so there is no `keyDown:` arm to keep in step with. AppKit offers a
        /// key equivalent to the view tree before the menu, and no view claims these, so
        /// the item is what runs — which is also what makes it discoverable.
        #[unsafe(method(resizeSplitLeft:))]
        fn menu_resize_split_left(&self, _sender: Option<&AnyObject>) {
            guard("resizeSplitLeft:", || {
                self.resize_split(SplitAxis::Vertical, -1.0)
            });
        }

        #[unsafe(method(resizeSplitRight:))]
        fn menu_resize_split_right(&self, _sender: Option<&AnyObject>) {
            guard("resizeSplitRight:", || {
                self.resize_split(SplitAxis::Vertical, 1.0)
            });
        }

        #[unsafe(method(resizeSplitUp:))]
        fn menu_resize_split_up(&self, _sender: Option<&AnyObject>) {
            guard("resizeSplitUp:", || {
                self.resize_split(SplitAxis::Horizontal, -1.0)
            });
        }

        #[unsafe(method(resizeSplitDown:))]
        fn menu_resize_split_down(&self, _sender: Option<&AnyObject>) {
            guard("resizeSplitDown:", || {
                self.resize_split(SplitAxis::Horizontal, 1.0)
            });
        }

        /// `Resize Split ▸ Equalize Splits` — `⌃⌘=`. Ghostty's `equalize_splits`, and the
        /// one action in that menu this app had nothing for before the row.
        #[unsafe(method(equalizeSplits:))]
        fn menu_equalize_splits(&self, _sender: Option<&AnyObject>) {
            guard("equalizeSplits:", || self.equalize_splits());
        }

        /// `Edit ▸ Find ▸` and the View menu. Seven items for four chords that were
        /// already live and findable nowhere (`R9f-01`).
        ///
        /// Each one calls what `on_key` calls, so the menu and the chord cannot answer
        /// differently — the failure `copy:` and `paste:` are written to avoid one menu up.
        #[unsafe(method(showFind:))]
        fn menu_show_find(&self, _sender: Option<&AnyObject>) {
            guard("showFind:", || {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .toggle_overlay(mt_gpu::OverlayKind::Find, current_time());
                self.sync_mouse_moved_events();
            });
        }

        #[unsafe(method(toggleCommandPalette:))]
        fn menu_toggle_command_palette(&self, _sender: Option<&AnyObject>) {
            guard("toggleCommandPalette:", || {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .toggle_overlay(mt_gpu::OverlayKind::Palette, current_time());
                self.sync_mouse_moved_events();
            });
        }

        /// `Window ▸ Show All Tabs` starts at the focused pane in AppKit's responder
        /// chain. Forward it to the one window-owned custom header; the menu itself is
        /// constructed lazily there and holds only stable tab IDs.
        #[unsafe(method(showAllTabs:))]
        fn menu_show_all_tabs(&self, _sender: Option<&AnyObject>) {
            guard("showAllTabs:", || {
                if let Some(window) = self.window() {
                    let _ = crate::window_background::show_all_tabs(&window);
                }
            });
        }

        /// Makes Window ▸ Tab Bar reflect the focused window instead of letting a fixed
        /// `Show` label invert hidden state. The move command uses the same admission check
        /// as its picker so a menu item cannot be enabled without a destination.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> Bool {
            guard_with("validateMenuItem:", Bool::NO, || {
                let Some(action) = item.action() else {
                    return Bool::YES;
                };
                if action == sel!(toggleTabBar:) {
                    return Bool::new(
                        self.window().is_some_and(|window| {
                            crate::window_background::validate_single_tab_visibility_menu_item(
                                &window, item,
                            )
                        }),
                    );
                }
                if action == sel!(moveTabToWindow:) {
                    return Bool::new(
                        MainThreadMarker::new().is_some_and(|mtm| {
                            self.window().is_some_and(|window| {
                                crate::tabmenu::has_move_tab_destination(mtm, &window)
                            })
                        }),
                    );
                }
                Bool::YES
            })
        }

        /// The hidden single-tab state has no pointer affordance in the header. Keep its
        /// per-window reveal command on the focused pane's responder path so Window ▸
        /// Show Tab Bar is enabled without changing the global setting.
        #[unsafe(method(toggleTabBar:))]
        fn menu_toggle_tab_bar(&self, _sender: Option<&AnyObject>) {
            guard("toggleTabBar:", || {
                if let Some(window) = self.window() {
                    crate::window_background::toggle_single_tab_visibility(&window);
                }
            });
        }

        /// Keyboard-accessible companion to physical tab dragging. The picker reuses
        /// the same stable-ID transfer transaction and revalidates its target on click.
        #[unsafe(method(moveTabToWindow:))]
        fn menu_move_tab_to_window(&self, _sender: Option<&AnyObject>) {
            guard("moveTabToWindow:", || {
                if let (Some(mtm), Some(window)) = (MainThreadMarker::new(), self.window()) {
                    let _ = crate::tabmenu::show_move_tab_menu(mtm, &window);
                }
            });
        }

        /// The beep is `on_key`'s: a search that could have found a match elsewhere and
        /// did not is worth reporting, and silence would read as a dead menu item.
        #[unsafe(method(findNext:))]
        fn menu_find_next(&self, _sender: Option<&AnyObject>) {
            guard("findNext:", || self.step_match(1));
        }

        #[unsafe(method(findPrevious:))]
        fn menu_find_previous(&self, _sender: Option<&AnyObject>) {
            guard("findPrevious:", || self.step_match(-1));
        }

        /// Standard macOS Find-menu names for Ghostty's `search_selection` (`⌘E`) and
        /// `scroll_to_selection` (`⌘J`). The menu and the direct chords share the calls.
        #[unsafe(method(useSelectionForFind:))]
        fn menu_use_selection_for_find(&self, _sender: Option<&AnyObject>) {
            guard("useSelectionForFind:", || self.search_selection());
        }

        #[unsafe(method(jumpToSelection:))]
        fn menu_jump_to_selection(&self, _sender: Option<&AnyObject>) {
            guard("jumpToSelection:", || self.scroll_to_selection());
        }

        #[unsafe(method(increaseFontSize:))]
        fn menu_increase_font_size(&self, _sender: Option<&AnyObject>) {
            guard("increaseFontSize:", || {
                self.apply_font_size_chord(FontSizeChord::Grow)
            });
        }

        #[unsafe(method(decreaseFontSize:))]
        fn menu_decrease_font_size(&self, _sender: Option<&AnyObject>) {
            guard("decreaseFontSize:", || {
                self.apply_font_size_chord(FontSizeChord::Shrink)
            });
        }

        #[unsafe(method(resetFontSize:))]
        fn menu_reset_font_size(&self, _sender: Option<&AnyObject>) {
            guard("resetFontSize:", || {
                self.apply_font_size_chord(FontSizeChord::Reset)
            });
        }

        /// The close `close_if_child_exited` handed to the run loop.
        #[unsafe(method(closeAfterChildExit))]
        fn close_after_child_exit(&self) {
            guard("closeAfterChildExit", || self.on_close_after_child_exit());
        }
    }

    unsafe impl CAMetalDisplayLinkDelegate for TerminalView {
        #[unsafe(method(metalDisplayLink:needsUpdate:))]
        fn metal_display_link_needs_update(
            &self,
            link: &CAMetalDisplayLink,
            update: &CAMetalDisplayLinkUpdate,
        ) {
            guard("metalDisplayLink:needsUpdate:", || {
                if !self.submit_suspended_retirement_update(link, update) {
                    self.on_frame(update);
                }
            });
        }
    }

);

/// Debug-only bridges for the AppKit restoration integration probe. They deliberately call
/// the shipped mutation paths rather than reproducing their view-tree edits in test code.
#[cfg(debug_assertions)]
impl TerminalView {
    #[doc(hidden)]
    pub fn split_for_restoration_probe(&self) {
        self.split_terminal(SplitAxis::Vertical, SplitSide::After);
    }

    #[doc(hidden)]
    pub fn resize_for_restoration_probe(&self, direction: f64) {
        self.resize_split(SplitAxis::Vertical, direction);
    }

    #[doc(hidden)]
    pub fn equalize_for_restoration_probe(&self) {
        self.equalize_splits();
    }

    #[doc(hidden)]
    pub fn toggle_maximized_for_restoration_probe(&self) {
        self.toggle_maximized();
    }

    #[doc(hidden)]
    pub fn close_for_restoration_probe(&self) -> bool {
        self.close_pane()
    }
}

#[path = "view/lifecycle.rs"]
mod lifecycle;

pub(crate) use lifecycle::{
    flush_presentation_layer_suspension, with_presentation_layer_transition,
};

#[path = "view/panes.rs"]
mod panes;

#[path = "view/input.rs"]
mod input;

pub(crate) use input::{clear_restoration_cwd_cache, seed_restoration_cwd_cache};

#[path = "view/geometry.rs"]
mod geometry;

impl TerminalView {
    /// Applies the existing drawable/display-link policy immediately on a custom-tab
    /// selection edge instead of waiting for the next 20 Hz model pump.
    pub(crate) fn sync_custom_tab_visibility(&self) {
        self.sync_window_state();
    }

    /// Ends one pane as part of a custom-tab transaction. The controller has already
    /// removed the tab from selection/order, so no callback can select it again.
    pub(crate) fn teardown_custom_tab(&self) {
        self.teardown_window_runtime();
    }

    /// Reconciles the production settings path for AppKit integration tests.
    #[doc(hidden)]
    pub fn adopt_settings_for_test(&self) {
        self.adopt_settings();
    }
}

pub use geometry::*;

#[cfg(test)]
#[path = "view/tests.rs"]
mod tests;
