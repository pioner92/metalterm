//! The terminal surface: a plain `NSView` backed by a `CAMetalLayer`.
//!
//! Not `MTKView` — we need manual control over drawable acquisition and present timing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSCursor, NSDragOperation, NSDraggingInfo, NSEvent, NSEventModifierFlags, NSPasteboard,
    NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF, NSSplitView, NSTextInputClient,
    NSTextInputContextKeyboardSelectionDidChangeNotification, NSView, NSWindow,
    NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_core_graphics::{
    CGColor, CGColorSpace, CGEventSource, CGEventSourceStateID, kCGColorSpaceSRGB,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotFound, NSNotification, NSNotificationCenter, NSPoint, NSRange,
    NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString,
};
use objc2_metal::MTLDevice;
use objc2_quartz_core::{
    CAFrameRateRange, CALayer, CAMetalDisplayLink, CAMetalDisplayLinkDelegate,
    CAMetalDisplayLinkUpdate, CAMetalLayer, CATransaction, kCAGravityTopLeft,
};

use mt_gpu::grid::TITLEBAR_POINTS;
use mt_gpu::{Button, DRAWABLE_FORMAT, MouseEvent, MouseModifiers, Renderer};

use crate::keys::{self, Modifiers};
use crate::pasteboard::{self, PromptPaste};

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
    if objc2_foundation::NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    let centre = unsafe { UNUserNotificationCenter::currentNotificationCenter() };
    unsafe {
        centre.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &block2::RcBlock::new(|_granted: objc2::runtime::Bool, _err: *mut objc2_foundation::NSError| {}),
        );
    }
    let content = unsafe { UNMutableNotificationContent::new() };
    // `OSC 9` carries no title of its own, so the app's name stands in rather than an
    // empty line: a banner with a blank title reads as a system message, not as ours.
    let title = if notification.title.is_empty() {
        "Metal Terminal"
    } else {
        &notification.title
    };
    unsafe {
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(&notification.body));
    }
    // A fresh identifier per post: reusing one *replaces* the banner already on screen,
    // which would silently collapse two finished builds into one.
    let identifier = NSString::from_str(&format!(
        "mt-osc-notification-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let request = unsafe {
        UNNotificationRequest::requestWithIdentifier_content_trigger(
            &identifier,
            &content,
            None,
        )
    };
    unsafe { centre.addNotificationRequest_withCompletionHandler(&request, None) };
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
    cell: (u16, u16),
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
    layer: Retained<CAMetalLayer>,
    renderer: RefCell<Renderer>,
    /// Display-link timestamp of the previous frame, for `dt`.
    last_timestamp: Cell<f64>,
    /// Set once the layer has a non-zero drawable size.
    sized: Cell<bool>,
    /// Packed `0xRRGGBBAA` currently on the layer's `backgroundColor`, so
    /// [`TerminalView::sync_layer_background`] can skip the common no-change case.
    layer_bg: Cell<Option<u32>>,
    link: RefCell<Option<Retained<CAMetalDisplayLink>>>,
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
    /// The pointer-down location and cell, retained until the gesture becomes a drag.
    selection_origin: Cell<Option<SelectionOrigin>>,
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
    /// Last rate asked of the display link, so a move between screens is reported once
    /// rather than on every focus and occlusion change.
    last_refresh: Cell<f32>,
    /// The composition in progress, if an input method has one open. The renderer shows
    /// it as a transient overlay at the same caret used by the candidate window.
    marked_text: RefCell<String>,
    marked_selection: Cell<NSRange>,
    /// Effective settings, resolved against the active keyboard layout. The key path
    /// reads these cells only; layout and settings lookups happen on change callbacks.
    left_option_mode: Cell<EffectiveOptionMode>,
    right_option_mode: Cell<EffectiveOptionMode>,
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
    /// One cell, in points — a minimum pane width measured in columns needs it.
    pub cell_points: f64,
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
            self.ivars().layer.clone().into_super()
        }

        /// A constant, so `guard` would only add a catch around `true` (#59).
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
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
                if self.route_through_input_method(event, option_mode) {
                    return;
                }
                self.on_key(event, option_mode);
            });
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
                self.ivars().marked_text.borrow_mut().clear();
                self.ivars()
                    .marked_selection
                    .set(NSRange::new(NSNotFound as usize, 0));
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .set_preedit("", current_time());
                let text = text_of(string);
                if text.is_empty() {
                    return;
                }
                let now = current_time();
                let mut renderer = self.ivars().renderer.borrow_mut();
                let accepted = renderer.send_input(text.as_bytes(), now, false);
                if input_loss_is_audible(accepted, renderer.child_exited()) {
                    objc2_app_kit::NSBeep();
                }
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

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("mouseDown:", || {
                let (point, cell) = self.event_grid_location(event);
                let iv = self.ivars();
                // An open panel takes the pointer as well as the keyboard. Outside it,
                // the click dismisses — the design's click-through.
                if iv.renderer.borrow().overlay_has_focus() {
                    let action = iv
                        .renderer
                        .borrow_mut()
                        .overlay_click(self.device_point(point), current_time());
                    if let Some(action) = action {
                        self.perform_shell_action(action);
                    }
                    self.flush_setting_change();
                    self.sync_mouse_moved_events();
                    return;
                }
                if titlebar_contains_y(self.bounds().size.height, point.y) {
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
                let device = self.device_point(point);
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
                let now = current_time();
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
                        modifiers_of(event),
                        now,
                    )
                {
                    iv.release_owed
                        .borrow_mut()
                        .mark_pressed(button_of(event), cell);
                    iv.selection_origin
                        .set(selection_origin_at([point.x, point.y], Some(cell)));
                    return;
                }
                // ⌘-click opens a recognised URL or path. Behind ⌘ deliberately: a
                // plain click in a terminal starts a selection, and a link that stole it
                // would make ordinary dragging unpredictable wherever output happens to
                // contain a path.
                //
                // The same predicate the underline is drawn from, so the affordance can
                // never promise a click this branch then declines.
                if link_hover_armed(event.modifierFlags())
                    && let Some(cell) = cell
                    && let Some(target) = iv.renderer.borrow().link_target(cell)
                {
                    open_target(&target);
                    return;
                }
                iv.selection_origin
                    .set(selection_origin_at([point.x, point.y], cell));
                // A second or third click on the same spot takes a word or the line, and
                // sets the granularity every later drag extends by. `clickCount` keeps
                // counting past three, so the modulo makes a fourth click start over —
                // which is what every other terminal does and what the hand expects.
                let clicks = event.clickCount();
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
                let (point, cell) = self.event_grid_location(event);
                // A thumb drag owns the gesture exclusively — it neither reports to a
                // child program nor falls through to selection, the same way a
                // selection drag already in progress does not restart as a fresh one.
                if let Some(offset) = iv.rail_dragging.get() {
                    let device = self.device_point(point);
                    iv.renderer
                        .borrow_mut()
                        .rail_drag_to(device[1] - offset, current_time());
                    return;
                }
                // Whether the child took the drag, not whether it is running the mouse at
                // all: with 1000 alone it asked for presses and releases and never for
                // motion, so `report_mouse` declines and the drag is the terminal's own
                // again. Gating on `mouse_tracking_active()` made that case report
                // nothing and select nothing.
                if let Some(cell) = cell {
                    let button = button_of(event);
                    let reported = iv.renderer.borrow_mut().report_mouse(
                        MouseEvent::Drag,
                        button,
                        cell,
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
                    renderer.begin_selection(origin.cell, now);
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
                if raw == 0.0 {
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
                    let lines = if event.hasPreciseScrollingDeltas() {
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
                // points; a wheel reports notches. Only the first is a position, so only
                // the first may be applied directly.
                let precise = event.hasPreciseScrollingDeltas();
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
                    let Some(cell) = self.event_grid_location(event).1 else {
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
                        renderer.report_mouse(MouseEvent::Wheel, button, cell, modifiers, now);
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
                renderer.pacer.note_input_activity(now);
                // Positive deltaY is a push away from the user, which walks back through
                // history.
                if precise {
                    // The finger is the animation: land exactly where it says, fractions
                    // of a line included.
                    renderer.scroll_drag(lines_delta, now);
                } else {
                    renderer.scroll_glide(lines_delta, now);
                }
            });
        }

        /// Only posted while a panel is open or ⌘ is held — see `sync_mouse_moved_events`.
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            guard("mouseMoved:", || {
                // Gated now that ⌘ alone turns this stream on: a pointer crossing the grid
                // with no panel up has nothing to say to the panel's row highlight, and
                // `device_point` asks the window for its backing scale on every sample.
                if self.ivars().renderer.borrow().overlay_has_focus() {
                    let point = self.convertPoint_fromView(event.locationInWindow(), None);
                    self.ivars()
                        .renderer
                        .borrow_mut()
                        .overlay_pointer(Some(self.device_point(point)), current_time());
                }
                self.sync_link_hover(
                    link_hover_armed(event.modifierFlags()),
                    Some(event.locationInWindow()),
                );
                if self.ivars().renderer.borrow().tracks_mouse_motion()
                    && let Some(cell) = self.event_grid_location(event).1
                {
                    self.ivars().renderer.borrow_mut().report_mouse(
                        MouseEvent::Motion,
                        Button::Left,
                        cell,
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
                if (tracking_active || owed.is_some())
                    && let Some(cell) =
                        release_report_cell(self.event_grid_location(event).1, owed)
                {
                    iv.renderer.borrow_mut().report_mouse(
                        MouseEvent::Release,
                        button,
                        cell,
                        modifiers_of(event),
                        current_time(),
                    );
                }
                iv.selection_origin.set(None);
                iv.selection_dragging.set(false);
                // Mouse-up ends an autoscroll however far outside the window it finished.
                iv.autoscroll_from.set(None);
            });
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            guard("rightMouseDown:", || self.report_button(event, MouseEvent::Press));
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
            let plain_command = mods.command
                && !flags.intersects(
                    NSEventModifierFlags::Control | NSEventModifierFlags::Option,
                );
            let chars = event
                .charactersIgnoringModifiers()
                .map(|value| value.to_string())
                .unwrap_or_default();
            let pane_chord = claims_pane_chord(
                key_code,
                mods,
                &chars,
                plain_command,
                self.ivars().renderer.borrow().overlay_has_focus(),
            );
            let handled = pane_chord && self.is_key_pane()
                // `⌘⌥` and an arrow, outside `plain_command` because Option is what makes
                // the chord. Claimed at all so no menu the system adds to the Window menu
                // can take it first.
                || focus_direction(key_code, mods).is_some() && self.is_key_pane()
                // `⌃⇥`/`⌃⇧⇥`, outside `plain_command` because Control is what makes these.
                // Claimed so AppKit's own Show Next Tab item — which it adds to the menu
                // set by `setWindowsMenu:` with this very chord — cannot take it first.
                // Not pane-gated: every pane in a window answers this identically, so the
                // leftmost one claiming it is the right answer as well.
                || tab_step(key_code, mods).is_some()
                // `⌘1`…`⌘9`. Not pane-gated for `tab_step`'s reason — a tab is a window,
                // and which pane in it asked is not part of the question. Claimed rather
                // than left to fall through to `keyDown:` so that nothing AppKit adds to
                // the Window menu can take a digit first.
                || goto_tab(&chars, mods).is_some();
            if handled {
                guard("performKeyEquivalent:on_key", || {
                    self.on_key(event, self.option_mode_for_event(event));
                });
            }
            handled
            })
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn view_did_change_backing_properties(&self) {
            guard("viewDidChangeBackingProperties", || {
                let _: () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
                self.resize_drawable();
            });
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
                // The link owns drawable acquisition, so it has to let go before
                // `resize_drawable` can take one for itself.
                if let Some(link) = self.ivars().link.borrow_mut().take() {
                    link.invalidate();
                    self.ivars().link_down_for_resize.set(true);
                }
                self.ivars().layer.setPresentsWithTransaction(true);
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
                self.ivars().layer.setPresentsWithTransaction(false);
                self.start_display_link();
            });
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            guard("viewDidMoveToWindow", || {
                let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
                self.resize_drawable();
                // The window is new to this pane and knows nothing about the setting the
                // renderer already read out of the file.
                let opacity = self
                    .ivars()
                    .renderer
                    .try_borrow()
                    .map_or(1.0, |renderer| renderer.window_opacity());
                self.sync_window_opacity(opacity);
                self.sync_resize_increments();
                self.observe_window();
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
                    self.clear_link_hover();
                    crate::app::unregister_view(self);
                }
            });
        }

        #[unsafe(method(windowStateChanged:))]
        fn window_state_changed(&self, _note: &NSNotification) {
            guard("windowStateChanged:", || {
                self.sync_window_state();
                // A move between displays can change the panel's rate.
                self.sync_frame_rate_range();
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
                    crate::tabmenu::forget(window.windowNumber());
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
        /// window directly and never asks the responder chain.
        #[unsafe(method(performClose:))]
        fn perform_close(&self, sender: Option<&AnyObject>) {
            guard("performClose:", || {
                if self.close_pane() {
                    return;
                }
                if let Some(window) = self.window() {
                    window.performClose(sender);
                }
            });
        }

        /// The File menu's Split Right and Split Left.
        ///
        /// Both items carry no target, so the responder chain brings them here — to the
        /// pane that has the keyboard. A menu item holding a particular view would split
        /// whichever pane happened to exist when the menu was built, and go on splitting
        /// that one after focus moved.
        #[unsafe(method(splitRight:))]
        fn menu_split_right(&self, _sender: Option<&AnyObject>) {
            guard("splitRight:", || self.split_terminal(SplitSide::Right));
        }

        #[unsafe(method(splitLeft:))]
        fn menu_split_left(&self, _sender: Option<&AnyObject>) {
            guard("splitLeft:", || self.split_terminal(SplitSide::Left));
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
        /// its child through `teardown_window_runtime` on the way out. Nothing asks first:
        /// this can end several running shells at once, and the confirmation both Ghostty
        /// and Warp show before that is not this task's to invent.
        #[unsafe(method(closeTab:))]
        fn menu_close_tab(&self, _sender: Option<&AnyObject>) {
            guard("closeTab:", || {
                if let Some(window) = self.window() {
                    window.performClose(None);
                }
            });
        }

        /// `⇧⌘W`: this window and every tab in its group.
        #[unsafe(method(closeWindow:))]
        fn menu_close_window(&self, _sender: Option<&AnyObject>) {
            guard("closeWindow:", || self.close_window_group());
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

        /// `Resize Split ▸ Move Divider Left` / `Right` — `⌃⌘←` and `⌃⌘→`.
        ///
        /// New in `R9f-01`, and the menu is the only path: `⌃⌘` was spent on nothing in
        /// this app, so there is no `keyDown:` arm to keep in step with. AppKit offers a
        /// key equivalent to the view tree before the menu, and no view claims these, so
        /// the item is what runs — which is also what makes it discoverable.
        #[unsafe(method(resizeSplitLeft:))]
        fn menu_resize_split_left(&self, _sender: Option<&AnyObject>) {
            guard("resizeSplitLeft:", || self.resize_split(-1.0));
        }

        #[unsafe(method(resizeSplitRight:))]
        fn menu_resize_split_right(&self, _sender: Option<&AnyObject>) {
            guard("resizeSplitRight:", || self.resize_split(1.0));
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
            _link: &CAMetalDisplayLink,
            update: &CAMetalDisplayLinkUpdate,
        ) {
            guard("metalDisplayLink:needsUpdate:", || self.on_frame(update));
        }
    }
);

impl TerminalView {
    pub fn new(mtm: MainThreadMarker, frame: NSRect, renderer: Renderer) -> Retained<Self> {
        let layer = CAMetalLayer::new();
        configure_layer(&layer, &renderer.gpu().device);
        let this = Self::alloc(mtm).set_ivars(Ivars {
            layer,
            renderer: RefCell::new(renderer),
            last_timestamp: Cell::new(0.0),
            sized: Cell::new(false),
            layer_bg: Cell::new(None),
            link: RefCell::new(None),
            link_down_for_resize: Cell::new(false),
            ticks: Cell::new(0),
            submitted: Cell::new(0),
            first_timestamp: Cell::new(0.0),
            steady_first_timestamp: Cell::new(0.0),
            steady_ticks: Cell::new(0),
            long_intervals: Cell::new(0),
            max_interval: Cell::new(0.0),
            start_wall: Cell::new(0.0),
            run_seconds: std::env::var("MT_RUN_SECONDS")
                .ok()
                .and_then(|v| v.parse().ok()),
            force_active: std::env::var("MT_FORCE_ACTIVE").is_ok_and(|v| v == "1"),
            scroll_test: std::env::var("MT_SCROLL_TEST")
                .ok()
                .and_then(|v| {
                    let (rate, after) = v.split_once('@').unwrap_or((v.as_str(), "0"));
                    Some((
                        rate.trim().parse::<f64>().ok()?,
                        after.trim().parse::<f64>().ok()?,
                    ))
                })
                .filter(|(rate, after)| *rate > 0.0 && *after >= 0.0),
            select_test: std::env::var("MT_SELECT_TEST")
                .ok()
                .and_then(|v| v.parse::<f64>().ok()),
            select_test_armed: Cell::new(false),
            resize_test: std::env::var("MT_RESIZE_TEST")
                .ok()
                .and_then(|v| {
                    let (w, h) = v.split_once(',').unwrap_or(("0", v.as_str()));
                    Some((w.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?))
                })
                .filter(|(w, h)| *w != 0.0 || *h != 0.0),
            resize_test_armed: Cell::new(false),
            split_test: std::env::var("MT_SPLIT_TEST").is_ok_and(|v| v == "1"),
            log_long: std::env::var("MT_LOG_LONG").is_ok_and(|v| v == "1"),
            model_pump_started: Cell::new(false),
            exit_close_scheduled: Cell::new(false),
            kept_for_failed_start: Cell::new(false),
            window_opacity: Cell::new(1.0),
            selection_origin: Cell::new(None),
            release_owed: RefCell::new(ReleaseOwed::default()),
            selection_dragging: Cell::new(false),
            rail_dragging: Cell::new(None),
            autoscroll_from: Cell::new(None),
            scroll_carry: Cell::new(0.0),
            scroll_carry_owner: Cell::new(0),
            mouse_moved_enabled: Cell::new(None),
            last_refresh: Cell::new(0.0),
            marked_text: RefCell::new(String::new()),
            marked_selection: Cell::new(NSRange::new(NSNotFound as usize, 0)),
            // Preserve the historical terminal-Alt behaviour until the first policy
            // sync immediately below resolves the actual input source and settings.
            left_option_mode: Cell::new(EffectiveOptionMode::LegacyUs),
            right_option_mode: Cell::new(EffectiveOptionMode::LegacyUs),
            last_title: RefCell::new(None),
            link_cursor: Cell::new(false),
            maximized: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setWantsLayer(true);
        this.registerForDraggedTypes(&dragged_types());
        this.sync_option_policy();
        this
    }

    /// Frames submitted versus display-link callbacks received. On an idle terminal the
    /// second number keeps climbing and the first does not — that is the pacer working.
    pub fn frame_counts(&self) -> (u64, u64) {
        (self.ivars().submitted.get(), self.ivars().ticks.get())
    }

    /// Captures the view, layer, renderer and PTY geometry without retaining a borrow.
    pub fn resize_snapshot(&self) -> ResizeSnapshot {
        let iv = self.ivars();
        let bounds = self.bounds().size;
        let drawable = iv.layer.drawableSize();
        let renderer = iv.renderer.borrow();
        let state = renderer.resize_state();
        let (scroll_position, content_origin_pixels, anchor_blank_pixels) =
            renderer.scroll_probe_for_test();
        let feed_clip = renderer.layout().feed_clip_band();
        let (submitted_frames, display_ticks) = self.frame_counts();
        ResizeSnapshot {
            bounds_points: [bounds.width, bounds.height],
            backing_scale: self.window().map_or(2.0, |window| window.backingScaleFactor()),
            drawable_pixels: [drawable.width, drawable.height],
            viewport_pixels: renderer.layout().viewport,
            grid: state.grid,
            session_grid: state.session_grid,
            alternate: state.alternate,
            scrollback: state.scrollback,
            view_offset: state.view_offset,
            cursor: state.cursor,
            scroll_position,
            content_origin_pixels,
            feed_clip_pixels: [feed_clip.0, feed_clip.1],
            cell_height_pixels: renderer.layout().cell_h,
            anchor_blank_pixels,
            submitted_frames,
            display_ticks,
        }
    }

    /// Counts a marker in the complete primary buffer, including scrollback.
    #[doc(hidden)]
    pub fn buffer_occurrences_for_test(&self, needle: &str) -> usize {
        self.ivars()
            .renderer
            .borrow()
            .buffer_occurrences_for_test(needle)
    }

    /// Moves the terminal's own history through the same renderer path as a precise
    /// trackpad drag. Window E2E uses this instead of synthesising an `NSEvent`, which
    /// keeps the test inside this process and independent of menu/view key routing.
    pub fn scroll_history_for_test(&self, lines: f64) -> bool {
        self.ivars()
            .renderer
            .borrow_mut()
            .scroll_drag(lines, current_time())
    }

    /// Selects one visible row through the renderer, without reading or writing the
    /// system pasteboard. Used by resize E2E to prove reflow keeps the same text chosen.
    pub fn select_line_for_test(&self, row: u16) -> Option<String> {
        let mut renderer = self.ivars().renderer.borrow_mut();
        renderer
            .select_line((0, row), current_time())
            .then(|| renderer.selected_text())
            .flatten()
    }

    /// Text named by the renderer's current selection; never touches `NSPasteboard`.
    pub fn selected_text_for_test(&self) -> Option<String> {
        self.ivars().renderer.borrow().selected_text()
    }

    pub fn hud_summary(&self) -> String {
        self.ivars().renderer.borrow().hud.summary()
    }

    /// Snaps the window's resize lattice to whole cells.
    ///
    /// A terminal can only ever show a whole number of columns and rows, so any width
    /// the lattice does not land on is a strip the grid cannot use. Squaring the two
    /// side insets in the layout instead would mean deriving column zero from the
    /// window's width, and that is what made the text shudder through a drag — the
    /// remainder moves with the width. Removing the remainder is the fix that has no
    /// such cost, and it is what every terminal that resizes in cells is doing.
    ///
    /// It also takes work off the drag: a step that changes no column now changes no
    /// geometry either, so there is no layout, no rewrap and no `TIOCSWINSZ` for it.
    ///
    /// AppKit ignores the increments in full screen and in a tiled split. The layout
    /// stays correct there — the unused strip simply reappears on the right.
    fn sync_resize_increments(&self) {
        let Some(window) = self.window() else { return };
        if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
            return;
        }
        let scale = window.backingScaleFactor().max(1.0);
        let layout = *self.ivars().renderer.borrow().layout();
        let (w, h) = (layout.cell_w / scale, layout.cell_h / scale);
        if w >= 1.0 && h >= 1.0 {
            window.setContentResizeIncrements(NSSize::new(w, h));
        }
    }

    /// What the split view has to know about a pane to draw the divider between two of
    /// them, all under one borrow.
    ///
    /// `None` while the renderer is borrowed elsewhere: `drawDividerInRect:` is AppKit's
    /// to schedule, and falling back to the shipped chrome for one relayout beats a
    /// `RefCell` panic inside a draw.
    pub fn pane_chrome(&self) -> Option<PaneChrome> {
        let renderer = self.ivars().renderer.try_borrow().ok()?;
        let layout = renderer.layout();
        let scale = layout.scale.max(1.0);
        Some(PaneChrome {
            band_points: layout.chrome_top / scale,
            cell_points: layout.cell_w / scale,
            theme: renderer.theme,
        })
    }

    /// Paints the layer under the drawable in the terminal's own background.
    ///
    /// Two things show it, and both used to be black: the strip a *growing* pane reveals
    /// before its first frame lands, and the whole of a pane that has never drawn — the
    /// new half of a fresh `⌘D` split. Black reads as a flash; the theme background reads
    /// as the terminal already being there.
    ///
    /// Keyed on the packed colour, so a live theme switch is picked up — `set_theme` runs
    /// inside `mt-gpu` and there is no AppKit hook on it — and a resize drag does not pay
    /// for a `CGColor` per frame.
    fn sync_layer_background(&self, bg: u32) {
        let iv = self.ivars();
        if iv.layer_bg.get() == Some(bg) {
            return;
        }
        iv.layer_bg.set(Some(bg));
        let [r, g, b, a] = bg.to_be_bytes().map(|c| f64::from(c) / 255.0);
        // Nothing at all under a translucent window, and the arithmetic is the reason
        // (`R9e-06`). This colour is composited *under* the drawable, so a pixel the grid
        // clear left at alpha `p` ends up at `p + layer_a * (1 - p)`: at 70 % over a layer
        // this used to leave at 70 %, the window reached the screen at **0.91**, which a
        // window-alone capture reported as alpha 232 of 255. Only `0` makes the window as
        // transparent as the row says it is. What it costs is the case this function was
        // written for — the strip a growing pane reveals before its first frame, and a
        // pane that has never drawn — which under a translucent window shows the desktop
        // rather than the terminal's colour. That is the same picture the window is about
        // to draw anyway, so it reads as the window being there early rather than as a
        // flash.
        let a = if window_is_opaque(iv.window_opacity.get()) {
            a
        } else {
            0.0
        };
        let color = CGColor::new_srgb(r, g, b, a);
        iv.layer.setBackgroundColor(Some(&color));
    }

    /// Applies `window.opacity` to the three things that have to agree about it.
    ///
    /// `isOpaque` is a promise to AppKit that every pixel of this view is drawn, and the
    /// window's own is the same promise one level up; a translucent drawable under either
    /// of them composites over whatever the window server last had there. The layer's
    /// background is the third, and it is why `layer_bg` is cleared here — that cache is
    /// keyed on the packed colour, which does not move when only the alpha does.
    ///
    /// **Applies unconditionally; the gate lives in each caller, because there are two
    /// different reasons to call and only one of them is about the value.** A pane can be
    /// taken out of one window and put into another — `close_pane` does that with a split's
    /// survivor — and the new window inherits none of this, so `viewDidMoveToWindow`
    /// re-applies at an unchanged value. An early return keyed on the value alone would
    /// leave that window opaque around a translucent drawable.
    ///
    /// The three routes to the value: `adopt_settings` (the settings window and `⌘⇧R`,
    /// through the broadcast), `viewDidMoveToWindow` (a pane arriving in a window), and the
    /// model pump, which is the only one that sees an edit made in `$EDITOR` —
    /// `Renderer::poll_settings_file` re-applies every row **inside** the renderer and
    /// tells nothing, so without the pump's check a live edit would move the clear alpha
    /// and leave `isOpaque` saying the window is solid (`R9e-06`).
    fn sync_window_opacity(&self, opacity: f64) {
        let iv = self.ivars();
        let opaque = window_is_opaque(opacity);
        iv.window_opacity.set(opacity);
        iv.layer.setOpaque(opaque);
        iv.layer_bg.set(None);
        if let Some(theme_bg) = self.theme_background() {
            self.sync_layer_background(theme_bg);
        }
        if let Some(window) = self.window() {
            window.setOpaque(opaque);
            // Clear, not the theme colour: an opaque window background is painted by the
            // window server *behind* the layer, so leaving it in place would show through
            // every translucent pixel instead of the desktop. Restored to AppKit's own
            // when the setting goes back to 100 %.
            let colour = if opaque {
                unsafe { objc2_app_kit::NSColor::windowBackgroundColor() }
            } else {
                unsafe { objc2_app_kit::NSColor::clearColor() }
            };
            window.setBackgroundColor(Some(&colour));
            // The shadow is cast from the opaque region, so it has to be re-derived or the
            // window keeps a rectangular shadow around a window you can see through.
            window.invalidateShadow();
        }
        self.setNeedsDisplay(true);
    }

    /// Performs a ring the session made, if the row asked for one.
    ///
    /// Which of the two acts it is comes from [`bell_action`], which is where the "only
    /// when the window is not key" rule lives and where it is tested — this function is
    /// the AppKit half and no test in this crate builds a window (`R9e-05`).
    fn ring_bell(&self, mode: Option<mt_core::settings::BellMode>) {
        let Some(mode) = mode else { return };
        let key = self.window().is_some_and(|window| window.isKeyWindow());
        match bell_action(mode, key) {
            Some(BellAction::Beep) => objc2_app_kit::NSBeep(),
            Some(BellAction::Attention) => {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                objc2_app_kit::NSApplication::sharedApplication(mtm).requestUserAttention(
                    objc2_app_kit::NSRequestUserAttentionType::InformationalRequest,
                );
            }
            None => {}
        }
    }

    /// This pane's palette background, for the layer under the drawable.
    fn theme_background(&self) -> Option<u32> {
        self.ivars()
            .renderer
            .try_borrow()
            .ok()
            .map(|renderer| renderer.theme.bg)
    }

    fn resize_drawable(&self) {
        let iv = self.ivars();
        let scale = self.window().map_or(2.0, |w| w.backingScaleFactor());
        let bounds = self.bounds();
        let px = NSSize::new(bounds.size.width * scale, bounds.size.height * scale);

        if px.width < 1.0 || px.height < 1.0 {
            iv.sized.set(false);
            return;
        }

        // One CATransaction with actions disabled, so the drawable resize does not get
        // an implicit animation.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        iv.layer.setContentsScale(scale);
        iv.layer.setDrawableSize(px);
        CATransaction::commit();

        iv.sized.set(true);
        let mut renderer = iv.renderer.borrow_mut();
        // Before the resize, not after: this is the moment the stale texture stops
        // covering the whole layer, so the colour behind it has to be right already.
        self.sync_layer_background(renderer.theme.bg);
        renderer.resize(px.width, px.height, scale);
        let now = current_time();
        renderer.pacer.note_activity(now);

        // A drawable may be taken here only while the display link is down, which is the
        // state `viewWillStartLiveResize` puts the view in on purpose. `CAMetalDisplayLink`
        // owns drawable acquisition (see `configure_layer`), and going behind it raises
        // `CAMetalLayerInvalidOperation`, "-nextDrawable should not be called when using
        // CAMetalDisplayLink". That is an Objective-C exception, so it does not panic and
        // land in `guard` — it unwinds into `catch_unwind`, which cannot catch a foreign
        // exception and aborts the process. 7be6630 drew here on every geometry change and
        // took the app down on the first `⌘D`; `tests/pane_lifecycle.rs` is the test that
        // now fails instead.
        //
        // The link being down is the real precondition, so it is what gets asked. Reading
        // it off `inLiveResize()` was only ever true by the pairing those two callbacks
        // keep, and a broken pairing should cost a missed frame, not the process.
        let link_down = iv.link.borrow().is_none();
        if self.inLiveResize() && link_down {
            // With the link down this is the only `poll_session` left, and the live
            // SIGWINCH a full-screen program gets is inert without it: the child writes
            // its repaint and nobody reads it until the drag ends.
            renderer.poll_session(now);
            if let Some(cpu_start) = renderer.prepare_frame(now, 0.0)
                && let Some(drawable) = iv.layer.nextDrawable()
            {
                renderer.encode_frame(now, cpu_start, &drawable, mt_gpu::Present::Deferred);
                iv.submitted.set(iv.submitted.get() + 1);
            }
        }
        drop(renderer);

        // The drag stands the link down and `viewDidEndLiveResize` puts it back. If that
        // pairing ever broke, the window would never draw again — so the restart is also
        // asserted here, on every later geometry change.
        //
        // Gated on *our own* flag rather than on `link.is_none()`: at startup the link is
        // legitimately absent and `start_display_link` must not run until the window has
        // a screen, or it binds to no display and never fires (see its own note).
        if !self.inLiveResize() && iv.link_down_for_resize.replace(false) {
            iv.layer.setPresentsWithTransaction(false);
            self.start_display_link();
        }
    }

    /// `MT_SPLITS=n` splits n times at startup and prints how many panes came out.
    ///
    /// Bring-up only, for the same reason `MT_SETTINGS_WINDOW` exists: ⌘⇧D is a chord, and
    /// what it does is an AppKit *ownership* question — whether the previous split view
    /// stayed alive — which no unit test in this crate can reach. `panes 3` after two
    /// splits is the whole assertion; the bug this was written for printed `panes 2`.
    pub(crate) fn split_for_bring_up(&self, count: usize) {
        for _ in 0..count {
            self.split_terminal(SplitSide::Right);
        }
        // SAFETY: main thread, and reading the view tree mutates nothing.
        let panes = unsafe { self.superview() }
            .and_then(|view| view.downcast::<NSSplitView>().ok())
            .map_or(1, |split| split.subviews().len());
        println!("panes {panes}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
    }

    /// Splits *this pane*: a second terminal beside it, drawing through the same context —
    /// same device, same pipelines, same 16 MB glyph atlas. Panes elsewhere in the window
    /// are not touched, so `⌘⇧D` twice gives three terminals, as it does in every other
    /// terminal that splits.
    ///
    /// # Ownership
    ///
    /// Every step below either hands a view to a new owner before the old one lets go, or
    /// holds it here in between. Getting that wrong does not crash — it silently drops a
    /// pane with a live `Session` and a running child in it.
    ///
    /// The pane is the whole content (`SplitPlacement::ContentView`):
    /// 1. `split` is created: the local `Retained` is its only owner.
    /// 2. `split.addSubview(self)` retains `self`; the window still owns it as its content
    ///    view at this point, so the move is covered from both sides.
    /// 3. `setContentView(split)` retains `split` and releases the old content view — which
    ///    is `self`, now owned by `split`.
    /// 4. The local `split` drops on return; the window owns it.
    ///
    /// The pane sits in a split already (`SplitPlacement::InParentSplit`):
    /// 1. `self.retain()` — an owner of this pane that belongs to this function, so no
    ///    step below can be the last release. The parent split is *not* the pane's only
    ///    owner by luck of `app::LIVE_VIEWS`; that is not something to lean on.
    /// 2. `addSubview:positioned:relativeTo:` puts the new split into the parent directly
    ///    above the pane. The parent retains it, the local `Retained` still owns it, and no
    ///    view leaves the parent — so nothing is released here at all.
    /// 3. `split.addSubview(&me)` moves the pane one level down. The parent releases it;
    ///    the retain from step 1 and `split`'s new one both outlive that. Because the pane
    ///    leaves the slot below the new split, the split slides into the pane's old index —
    ///    every sibling keeps its position, and the parent's dividers keep theirs, because
    ///    the split was built with the pane's exact frame.
    /// 4. The local `split` drops on return; the parent owns it.
    ///
    /// The pane moves between two superviews that are both in the window, so its `window`
    /// never becomes nil and none of its per-window runtime (observers, model pump, display
    /// link) is torn down and rebuilt underneath it.
    ///
    /// `side` decides which of the new split's two slots the new pane takes, and nothing
    /// else: both slots are inside the rectangle this pane already held, so neither the
    /// parent's dividers nor its other panes can tell the two apart.
    fn split_terminal(&self, side: SplitSide) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(window) = self.window() else { return };
        // A split changes the tree the maximized pane's saved dividers were measured
        // against, so the layout goes back first and the split happens in it. The
        // alternative — dropping the saved positions and splitting the collapsed layout —
        // loses the arrangement the user had and leaves panes at zero width in it.
        self.restore_maximized_in_window();

        let me: &NSView = self;
        let is_content_view = window
            .contentView()
            .is_some_and(|content| std::ptr::eq(&*content, me));
        // A content view's superview is the window's private frame view, so this is only
        // ever consulted for a pane that is not the content view.
        let parent = unsafe { self.superview() };
        let parent_split = parent
            .as_deref()
            .and_then(|view| view.downcast_ref::<NSSplitView>());
        let index_in_parent = parent_split.and_then(|parent| {
            parent
                .subviews()
                .iter()
                .position(|sub| std::ptr::eq(&*sub, me))
        });

        let placement = split_placement(is_content_view, index_in_parent);
        if placement == SplitPlacement::Unknown {
            // Nothing is released on this path. Guessing where the result goes is what
            // loses a pane, so the split simply does not happen.
            eprintln!("metalterm: this terminal is not in a place that can be split");
            return;
        }

        // After the decision: a failed split must not have created a session first.
        let ctx = Rc::clone(self.ivars().renderer.borrow().context());
        let renderer = match Renderer::new(ctx, window.backingScaleFactor()) {
            Ok(renderer) => renderer,
            Err(error) => {
                eprintln!("metalterm: could not create split: {error}");
                return;
            }
        };
        let frame = match placement {
            // The window resizes its content view anyway; `bounds` is what the first split
            // has always used and what `adjustSubviews` below measures against.
            SplitPlacement::ContentView => self.bounds(),
            // In a parent, the split has to take over exactly the rectangle the pane held,
            // or the parent's dividers move.
            _ => self.frame(),
        };
        // The subclass, not a bare `NSSplitView`: its divider stops at the header band.
        // `close_pane` and `split_placement` reach a parent by downcasting to
        // `NSSplitView`, which a subclass still satisfies — asserted in `divider_probe`
        // rather than assumed, because both of those paths fail silently.
        let split = PaneSplitView::new(mtm, frame);
        let second = TerminalView::new(mtm, frame, renderer);

        match placement {
            SplitPlacement::ContentView => {
                for view in in_order(side, self, &second) {
                    split.addSubview(view);
                }
                window.setContentView(Some(&split));
            }
            SplitPlacement::InParentSplit { index } => {
                // `parent_split` is `Some` for this arm by construction.
                let Some(parent) = parent_split else { return };
                // An owner of this pane that belongs to this function, held across both
                // moves below so neither can be the last release.
                let pane = self.retain();
                let pane_view: &NSView = &pane;
                let split_view: &NSView = &split;
                parent.addSubview_positioned_relativeTo(
                    split_view,
                    NSWindowOrderingMode::Above,
                    Some(pane_view),
                );
                // The pane leaves the parent on whichever of these two moves carries it,
                // and the split slides into its slot then — the order inside the new split
                // does not change that.
                for view in in_order(side, pane_view, &second) {
                    split.addSubview(view);
                }
                // The pane's slot is the split's slot now. A mismatch would mean a sibling
                // moved, and this is the one place that would ever be true.
                let landed = parent
                    .subviews()
                    .iter()
                    .position(|sub| std::ptr::eq(&*sub, split_view));
                if landed != Some(index) {
                    eprintln!(
                        "metalterm: split landed at {landed:?}, not in its pane's slot {index}"
                    );
                }
            }
            // Returned above, before a session was created for it.
            SplitPlacement::Unknown => return,
        }

        split.adjustSubviews();
        // The new split holds exactly two panes, so this is a half — but through the same
        // tested arithmetic every other divider goes through, rather than a second formula
        // that happens to agree at n = 2.
        even_dividers(&split);
        window.makeFirstResponder(Some(&second));
        // The new pane opens where this one is, which is what every terminal it competes
        // with does. Read before the new session starts, from this pane's OSC 7 state.
        let inherited = self.session_cwd();
        second.start_clock_in(inherited.as_deref().map(std::path::Path::new));
        second.start_display_link();
    }

    /// Closes *this pane*, and reports whether it did. `false` means the pane is the
    /// window's whole content and `performClose:` has a window to close instead.
    ///
    /// # Ownership
    ///
    /// The mirror of `split_terminal`, and it earns the same care for the same reason:
    /// nothing here crashes when the order is wrong. It either drops a pane whose child is
    /// still running, or — the failure this whole path exists to avoid — leaves one alive
    /// that nothing draws any more. `app::LIVE_VIEWS` retains every pane, so a pane removed
    /// from the hierarchy and not taken off that list keeps its `Session`, keeps its child,
    /// stops draining the pty, and is regridded by every settings change for the life of
    /// the process. On screen that is indistinguishable from a pane that closed (7d0b59c).
    ///
    /// Common to every arm:
    /// 1. `self.retain()` — an owner of this pane belonging to this function, so no step
    ///    below can be the last release of the object running them.
    /// 2. `teardown_window_runtime` — display link invalidated, model pump flagged to
    ///    stop, window observers dropped, session closed. The same call `windowWillClose:`
    ///    makes, because a pane that closes on its own has exactly the same runtime to
    ///    take down.
    /// 3. `removeFromSuperview` — the parent releases the pane. Step 1 covers it.
    /// 4. `app::unregister_view` — *after* step 3, not before: removal makes the window
    ///    nil, which fires `viewDidMoveToWindow`, which is where registration happens.
    /// 5. The retain from step 1 is autoreleased rather than dropped, so the last release
    ///    cannot land while the object is still inside one of its own methods. The pane
    ///    deallocates on the run loop with its `Renderer` — which no longer carries a
    ///    `Session` for `Drop` to shut down, step 2 having already hung up on the child
    ///    (`SIGHUP`, then `SIGKILL` if it is still there 200 ms later) off the main thread.
    ///    Deallocation is no longer what reaps the child, only what frees the pixels.
    ///
    /// Then, by shape:
    ///
    /// The parent split is the window's content view (`CollapseIntoContentView`):
    /// 6. `setContentView(survivor)` retains the survivor and releases the split — which
    ///    is the survivor's superview at that moment. The survivor was retained before the
    ///    pane left, so which of those two AppKit does first cannot matter. The window
    ///    sizes its new content view itself.
    ///
    /// The parent split sits in another split (`CollapseIntoGrandparent`):
    /// 6. `addSubview:positioned:relativeTo:` moves the survivor into the grandparent
    ///    directly above the parent. The grandparent retains it, the parent releases it,
    ///    and the local `Retained` spans the gap. Nothing leaves the window, so no pane in
    ///    the survivor's subtree sees its window go nil.
    /// 7. The survivor takes the parent's exact frame **before** the parent is removed:
    ///    that removal is what makes the grandparent lay out again, and a survivor still
    ///    carrying parent-relative geometry is how a neighbouring divider moves.
    /// 8. `parent.removeFromSuperview()` — the grandparent releases the parent, and the
    ///    survivor slides down into its slot, exactly as the new split slid into the
    ///    pane's slot in `split_terminal`.
    fn close_pane(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        // Before the tree changes, for `split_terminal`'s reason: the saved dividers belong
        // to the layout as it stands. Restoring first also means a pane closed while
        // another is maximized gives the window back the arrangement it had, rather than
        // leaving panes collapsed to nothing with no chord left to un-collapse them.
        self.restore_maximized_in_window();

        let me: &NSView = self;
        let is_content_view = window
            .contentView()
            .is_some_and(|content| std::ptr::eq(&*content, me));
        // A content view's superview is the window's private frame view, so this is only
        // ever consulted for a pane that is not the content view.
        let parent = unsafe { self.superview() };
        let parent_split = parent
            .as_deref()
            .and_then(|view| view.downcast_ref::<NSSplitView>());
        let siblings = parent_split.map(|parent| parent.subviews().len());
        let parent_is_content_view = parent_split.is_some_and(|split| {
            let split_view: &NSView = split;
            window
                .contentView()
                .is_some_and(|content| std::ptr::eq(&*content, split_view))
        });
        let grandparent = parent_split.and_then(|split| unsafe { split.superview() });
        let grandparent_split = grandparent
            .as_deref()
            .and_then(|view| view.downcast_ref::<NSSplitView>());
        let parent_index = match (parent_split, grandparent_split) {
            (Some(split), Some(grand)) => {
                let split_view: &NSView = split;
                grand
                    .subviews()
                    .iter()
                    .position(|sub| std::ptr::eq(&*sub, split_view))
            }
            _ => None,
        };

        let removal = pane_removal(
            is_content_view,
            siblings,
            parent_is_content_view,
            parent_index,
        );
        match removal {
            // Nothing to close but the window, which is not this method's to close.
            PaneRemoval::LastPane => return false,
            PaneRemoval::Unknown => {
                eprintln!(
                    "metalterm: this terminal is not in a place that can be closed on its own"
                );
                return true;
            }
            _ => {}
        }

        // Both taken while the tree is still whole. The survivor is retained here so that
        // no step below can be its last release, and the focus target is a pane the
        // removal does not touch — it is only read for its identity.
        let survivor = parent_split.and_then(|split| {
            let subviews = split.subviews();
            subviews
                .iter()
                .find(|sub| !std::ptr::eq(&**sub, me))
                .map(|sub| sub.retain())
        });
        let panes = self.panes_in_window();
        let focus = panes
            .iter()
            .position(|pane| std::ptr::eq(&**pane, self))
            .and_then(|index| pane_to_focus_after_close(panes.len(), index))
            .map(|index| panes[index].clone());

        let me_owned = self.retain();
        self.teardown_window_runtime();
        self.removeFromSuperview();
        crate::app::unregister_view(self);

        match (removal, parent_split, survivor, grandparent_split) {
            (PaneRemoval::RemoveFromSplit, Some(split), _, _) => {
                // Close the gap the pane left. Unreachable today — `split_terminal` only
                // ever builds two-child splits — but a split that keeps its other children
                // has to lay them out again, or the pane's rectangle stays empty.
                split.adjustSubviews();
            }
            (PaneRemoval::CollapseIntoContentView, _, Some(survivor), _) => {
                window.setContentView(Some(&survivor));
            }
            // The grandparent is matched rather than unwrapped — it is `Some` for this arm
            // by construction, and a match keeps this function to one exit, so the retain
            // taken above is always released the same way.
            (
                PaneRemoval::CollapseIntoGrandparent { index },
                Some(split),
                Some(survivor),
                Some(grand),
            ) => {
                let split_view: &NSView = split;
                let frame = split_view.frame();
                grand.addSubview_positioned_relativeTo(
                    &survivor,
                    NSWindowOrderingMode::Above,
                    Some(split_view),
                );
                survivor.setFrame(frame);
                split_view.removeFromSuperview();
                // The parent's slot is the survivor's slot now. A mismatch would mean a
                // sibling moved, and this is the one place that would ever be true.
                let landed = grand
                    .subviews()
                    .iter()
                    .position(|sub| std::ptr::eq(&*sub, &*survivor));
                if landed != Some(index) {
                    eprintln!(
                        "metalterm: the surviving pane landed at {landed:?}, not in its split's slot {index}"
                    );
                }
            }
            // Unreachable: every arm above `Unknown` has a parent split, and both collapses
            // have a survivor. The pane is already out and torn down, so what is left is a
            // split with one child in it — worth saying so rather than leaving it to be
            // found by eye.
            _ => eprintln!("metalterm: closed a pane but could not collapse its split"),
        }

        if let Some(target) = focus {
            // Checked: `makeFirstResponder` refuses a view that is not in the window, and
            // the fallback matters more than the target — a window whose first responder
            // is the window swallows every keystroke typed into it.
            if !window.makeFirstResponder(Some(&target)) {
                window.makeFirstResponder(None);
            }
        }

        // Not `drop`: this is a method on the object being released, and the run loop is
        // the right place for the last one to land.
        let _ = Retained::autorelease_ptr(me_owned);
        true
    }

    /// `exit` closes the terminal, the way Ghostty does. Called straight after the pump
    /// that may have seen the child go, from the frame path and from the model pump.
    ///
    /// One already-cached bool on every ordinary frame, no allocation; everything past it
    /// runs at most once per session.
    ///
    /// # Why the close is handed to the run loop
    ///
    /// This runs with `ivars().renderer` mutably borrowed by the caller, and the close
    /// borrows it again — `close_pane` → `teardown_window_runtime` → `borrow_mut`, which
    /// is a `RefCell` panic. From `on_frame` it is worse than a panic: the close
    /// invalidates the display link from inside that link's own delegate callback and
    /// releases the view, so the callback would carry on running on a freed object. A
    /// zero-delay `performSelector:` retains the view and fires on the next turn of the
    /// main run loop, with the frame finished and every borrow dropped.
    fn close_if_child_exited(&self, renderer: &Renderer) {
        if !renderer.child_exited() || self.ivars().kept_for_failed_start.get() {
            return;
        }
        match exit_disposition(
            renderer.child_exit(),
            renderer.shell_reached_prompt(),
            renderer.session_age(),
            renderer.close_on_exit(),
        ) {
            // The pane stays because the user asked it to, and the exit footer already
            // says whose shell ended and how. Nothing is latched and nothing is printed.
            ExitDisposition::Stay | ExitDisposition::Wait => return,
            ExitDisposition::Keep => {
                self.ivars().kept_for_failed_start.set(true);
                // Once per pane, and the only line this path prints: the footer and
                // whatever the shell wrote before it died are already on screen, but a
                // window that stays open for no visible reason is worth explaining to
                // whoever launched the app from a terminal.
                eprintln!(
                    "metalterm: the shell exited before its first prompt — keeping the \
                     window so its output can be read"
                );
                return;
            }
            ExitDisposition::Close => {}
        }
        if self.ivars().exit_close_scheduled.replace(true) {
            return;
        }
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(closeAfterChildExit),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.0f64,
            ];
        }
    }

    /// Closes the pane whose child has gone, a run-loop turn after the pump that saw it.
    ///
    /// The session is asked again rather than trusted: in between it can have been
    /// restarted (`start_session`) or taken down with its window, and this is the one
    /// place that would act on the answer from before.
    fn on_close_after_child_exit(&self) {
        self.ivars().exit_close_scheduled.set(false);
        if self.ivars().kept_for_failed_start.get() {
            return;
        }
        let renderer = self.ivars().renderer.borrow();
        let disposition = exit_disposition(
            renderer.child_exit(),
            renderer.shell_reached_prompt(),
            renderer.session_age(),
            renderer.close_on_exit(),
        );
        drop(renderer);
        if disposition != ExitDisposition::Close {
            return;
        }
        if self.close_pane() {
            return;
        }
        // The last pane in the window, so the window goes — down the path `⌘W` already
        // takes, `windowWillClose:` and all. A tab group's next tab is AppKit's to pick.
        if let Some(window) = self.window() {
            window.performClose(None);
        }
    }

    /// Closes this window and every tab sharing its group — `⇧⌘W`.
    ///
    /// The group is copied out before the first close: closing a tab takes it out of the
    /// group, and walking a collection that is being emptied underneath skips half of it.
    /// A window with no group is just itself, which is the one-window case.
    fn close_window_group(&self) {
        let Some(window) = self.window() else { return };
        let group: Vec<Retained<NSWindow>> = window
            .tabGroup()
            .map(|group| group.windows().iter().collect())
            .unwrap_or_default();
        if group.is_empty() {
            window.performClose(None);
            return;
        }
        for tab in group {
            tab.performClose(None);
        }
    }

    /// One font-size step. `on_key`'s chord and the View menu's three items are the same
    /// call — the palette is a second way to reach an action, never a second one.
    fn apply_font_size_chord(&self, chord: FontSizeChord) {
        let mut renderer = self.ivars().renderer.borrow_mut();
        match chord {
            FontSizeChord::Grow => renderer.grow_font_size(),
            FontSizeChord::Shrink => renderer.shrink_font_size(),
            FontSizeChord::Reset => renderer.reset_font_size(),
        }
        drop(renderer);
        // Tells the other windows, and — `broadcast_settings` re-enters every live view
        // including this one — re-syncs this window's own resize increments, which a new
        // cell size just invalidated.
        self.flush_setting_change();
    }

    /// `⌘G` / `⌘⇧G`, and `Edit ▸ Find ▸ Find Next` / `Find Previous`.
    fn step_match(&self, direction: i8) {
        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        let stepped = if direction < 0 {
            renderer.prev_match(now)
        } else {
            renderer.next_match(now)
        };
        drop(renderer);
        if stepped.is_none() {
            // Nothing to walk to. The system beep is what tells the hand that, rather than
            // the key silently doing nothing.
            objc2_app_kit::NSBeep();
        }
    }

    /// `⌘1`…`⌘8` and `⌘9`: the tab by its position in the group.
    ///
    /// A window with no tab group is a window with one tab, and `⌘1` on it is already
    /// where it asks to be — so the whole family is silent there rather than beeping at a
    /// user who typed the chord they use everywhere else. Out of range is the same
    /// silence: `⌘7` in a group of three is a request that cannot be honoured, not an
    /// error, and Ghostty does nothing with it either.
    fn select_tab(&self, target: TabTarget) {
        let Some(window) = self.window() else { return };
        let Some(group) = window.tabGroup() else { return };
        let tabs = group.windows();
        let index = match target {
            TabTarget::Index(index) => index,
            TabTarget::Last => match tabs.len().checked_sub(1) {
                Some(last) => last,
                None => return,
            },
        };
        let Some(tab) = tabs.iter().nth(index) else {
            return;
        };
        // `makeKeyAndOrderFront:` rather than `setSelectedWindow:`: selecting the tab
        // without giving it the keyboard leaves the typing in the tab that just went
        // behind, which is the one thing this chord is for.
        tab.makeKeyAndOrderFront(None);
    }

    /// Every terminal in this pane's window, left to right.
    fn panes_in_window(&self) -> Vec<Retained<TerminalView>> {
        let mut panes = Vec::new();
        if let Some(window) = self.window()
            && let Some(content) = window.contentView()
        {
            collect_panes(&content, &mut panes);
        }
        panes
    }

    /// Moves the keyboard to the next pane along, wrapping. `⌘]` is 1 and `⌘[` is -1.
    fn focus_pane(&self, delta: isize) {
        let Some(window) = self.window() else {
            return;
        };
        let panes = self.panes_in_window();
        let Some(index) = panes.iter().position(|pane| std::ptr::eq(&**pane, self)) else {
            return;
        };
        // An unsplit window has nowhere to go. Silently, unlike `⌘G`'s beep: there is no
        // failed search to report, only a chord that does not apply here.
        let Some(target) = neighbour_pane(panes.len(), index, delta) else {
            return;
        };
        window.makeFirstResponder(Some(&panes[target]));
    }

    /// Moves the keyboard to the pane in `direction`, and nowhere when there is none.
    ///
    /// The frames are converted into the window's space first: `frame` is in the parent
    /// split's coordinates, and two panes in different nested splits have no common one.
    fn focus_pane_toward(&self, direction: FocusDirection) {
        let Some(window) = self.window() else {
            return;
        };
        let panes = self.panes_in_window();
        let Some(index) = panes.iter().position(|pane| std::ptr::eq(&**pane, self)) else {
            return;
        };
        let rects: Vec<PaneRect> = panes
            .iter()
            .map(|pane| {
                let view: &NSView = pane;
                let rect = view.convertRect_toView(view.bounds(), None);
                [
                    rect.origin.x,
                    rect.origin.y,
                    rect.size.width,
                    rect.size.height,
                ]
            })
            .collect();
        // Silently when there is no pane that way, like `focus_pane`: an arrow at the edge
        // of the window is a chord that does not apply here, not a failure to report.
        let Some(target) = pane_in_direction(&rects, index, direction) else {
            return;
        };
        window.makeFirstResponder(Some(&panes[target]));
    }

    /// The splits between this pane and the window's content view, innermost first, each
    /// with the index of the child the walk came up through.
    ///
    /// Empty for an unsplit window: its pane is the content view and has nothing to take
    /// space from. The walk stops at the first superview that is not a split — for the
    /// content view that is the window's private frame view, which is exactly where it
    /// should stop.
    fn split_chain(&self) -> Vec<(Retained<NSSplitView>, usize)> {
        let mut chain = Vec::new();
        let mut child: Retained<NSView> = Retained::into_super(self.retain());
        // SAFETY: main thread, and reading the view tree mutates nothing.
        while let Some(parent) = unsafe { child.superview() } {
            let Ok(split) = parent.downcast::<NSSplitView>() else {
                break;
            };
            let Some(index) = split
                .subviews()
                .iter()
                .position(|sub| std::ptr::eq(&*sub, &*child))
            else {
                break;
            };
            chain.push((split.clone(), index));
            child = Retained::into_super(split);
        }
        chain
    }

    /// `⌘⇧↩`: this pane fills the tab, or goes back to where it was.
    ///
    /// One toggle is a resize, so the child gets a `SIGWINCH` and a full-screen program
    /// reflows — out and back again. That is what Warp does and is the point of the
    /// feature; the collapsed panes are the ones that cost nothing, because a zero-width
    /// pane never reaches `resize_drawable`'s one-pixel floor and is never told anything.
    fn toggle_maximized(&self) {
        if self.restore_maximized() {
            return;
        }
        // Whichever pane holds the tab gives it back first. `⌘]` still reaches a pane
        // collapsed to nothing, so without this a second `⌘⇧↩` saved the *collapsed*
        // layout as its own restore state — two panes then holding positions, one of them
        // for a layout that no longer exists. The one-maximized-pane invariant
        // `restore_maximized_in_window` leans on is enforced here or nowhere.
        self.restore_maximized_in_window();
        self.maximize_pane();
    }

    /// `⌃⌘←` / `⌃⌘→`: moves one divider by [`RESIZE_SPLIT_STEP_POINTS`].
    ///
    /// **The divider, not the pane.** Ghostty's own menu calls these *Move Divider Left*
    /// and *Move Divider Right*, which is the honest description: which pane grows
    /// depends on which side of the divider it is, and a title promising "grow this pane"
    /// would be wrong for half the panes in the window.
    ///
    /// The divider is the one on the focused pane's trailing edge — its right, since
    /// splits are vertical — and the one on its leading edge when it is the last pane and
    /// has no trailing divider of its own. In the innermost split it sits in: an outer
    /// divider moves whole subtrees, which is not what the hand asking for a nudge meant.
    ///
    /// The clamp is AppKit's. `setPosition:ofDividerAtIndex:` runs the split delegate's
    /// `constrainMinCoordinate:`, which is where `MIN_PANE_COLUMNS` lives, so a target
    /// past a neighbour's minimum lands on the minimum rather than through it.
    fn resize_split(&self, direction: f64) {
        // A maximized pane's saved positions describe the splits as they were, and moving
        // a divider makes them describe a layout that no longer exists — the very state
        // `restore_maximized_in_window`'s own doc says not to leave a pane in. Un-maximize
        // first, so `⌃⌘→` after `⌘⇧↩` nudges the layout the user can see rather than
        // editing one they cannot, and the next `⌘⇧↩` maximizes instead of undoing them.
        self.restore_maximized_in_window();
        let chain = self.split_chain();
        // An unsplit window has no divider. Silently, like `focus_pane` with nowhere to
        // go: the chord does not apply here rather than having failed.
        let Some((split, index)) = chain.first() else {
            return;
        };
        let positions = divider_positions(split);
        let Some((divider, target)) = divider_move(
            &positions,
            *index,
            direction * RESIZE_SPLIT_STEP_POINTS,
            split_length(split),
        ) else {
            return;
        };
        split.setPosition_ofDividerAtIndex(target, divider as isize);
    }

    /// `⌃⌘=`: every divider in the window back onto an even share.
    ///
    /// Every split, not just the focused pane's: Ghostty's `equalize_splits` is about the
    /// window, and a nested layout half-equalised is a state nobody asked for.
    ///
    /// **Outermost first**, which is `restore_maximized`'s order and for its reason: an
    /// inner split lives inside a pane of the one above it, so until that pane is its own
    /// size the inner split's length — and every position computed from it — is wrong.
    /// `settle_dividers` then does the sweeping, because one pass of `setPosition:` moves
    /// width only between the two panes touching each divider.
    fn equalize_splits(&self) {
        // Same reason as `resize_split`: equalizing over a maximized pane leaves a saved
        // layout the next `⌘⇧↩` would restore, silently throwing the equalize away.
        self.restore_maximized_in_window();
        for split in self.splits_in_window() {
            let panes = split.subviews().len();
            let targets = equalize_moves(split_length(&split), panes, split.dividerThickness());
            if targets.is_empty() {
                continue;
            }
            settle_dividers(
                &targets,
                || divider_positions(&split),
                |index, position| split.setPosition_ofDividerAtIndex(position, index as isize),
            );
        }
    }

    /// Every split in this pane's window, outermost first.
    ///
    /// The chain on its own is not enough to restore from. Maximizing collapses a
    /// *sibling* subtree to nothing, and a split inside one loses its proportions on the
    /// way: AppKit cannot scale `[0, 0]` back into anything but an even share. Measured
    /// (`examples/maximize_probe.rs`): a 303/562 split beside the maximized pane came back
    /// 433/433. So the whole tree is saved, and the whole tree is put back.
    fn splits_in_window(&self) -> Vec<Retained<NSSplitView>> {
        fn descend(view: &NSView, out: &mut Vec<Retained<NSSplitView>>) {
            // Pre-order, which is what makes the list outermost-first.
            if let Some(split) = view.downcast_ref::<NSSplitView>() {
                out.push(split.retain());
            }
            for sub in view.subviews().iter() {
                descend(&sub, out);
            }
        }
        let mut splits = Vec::new();
        if let Some(window) = self.window()
            && let Some(content) = window.contentView()
        {
            descend(&content, &mut splits);
        }
        splits
    }

    /// Gives this pane every split it sits in, and remembers what that took away.
    fn maximize_pane(&self) {
        let chain = self.split_chain();
        if chain.is_empty() {
            // An unsplit window: the pane already has everything. Silently, like
            // `focus_pane` with nowhere to go — the chord does not apply here.
            return;
        }
        // Read before anything moves, and the splits themselves are kept rather than
        // re-derived at restore time: identity is what makes the two lists line up.
        let saved: Vec<SavedSplit> = self
            .splits_in_window()
            .into_iter()
            .map(|split| SavedSplit {
                positions: divider_positions(&split),
                total: split_length(&split),
                split,
            })
            .collect();
        crate::split::without_pane_minimum(|| {
            // Innermost first, so each split still has its own length when its dividers
            // are set. The restore walks the other way for the same reason.
            for (split, index) in &chain {
                let panes = split.subviews().len();
                let thickness = split.dividerThickness();
                for (divider, position) in
                    maximize_moves(split_length(split), panes, thickness, *index)
                {
                    split.setPosition_ofDividerAtIndex(position, divider as isize);
                }
            }
        });
        *self.ivars().maximized.borrow_mut() = Some(saved);
    }

    /// Puts every divider back where it was, and reports whether there was anything to put
    /// back.
    ///
    /// **Outermost first**, which is the mirror of the walk that took them away: a nested
    /// split is inside a pane of the one above it, so until that one is back at its own
    /// size this one is still stretched across the whole window and its saved positions
    /// mean nothing in it. Measured innermost-first (`examples/maximize_probe.rs`): a
    /// 180/190 inner split came back 179.5/190.5 and drifted 3.5 pt over seven round trips.
    ///
    /// The saved positions are scaled by however much the split's own length has changed
    /// since, which — in this order — is only ever the window itself having been resized
    /// while the pane was maximized. The ratio is exactly 1.0 when it has not, and
    /// multiplying by it is exact.
    fn restore_maximized(&self) -> bool {
        let Some(saved) = self.ivars().maximized.borrow_mut().take() else {
            return false;
        };
        crate::split::without_pane_minimum(|| {
            for level in &saved {
                let split = &level.split;
                let scale = if level.total > 0.0 {
                    split_length(split) / level.total
                } else {
                    1.0
                };
                let targets: Vec<f64> = level.positions.iter().map(|p| p * scale).collect();
                settle_dividers(
                    &targets,
                    || divider_positions(split),
                    |index, position| split.setPosition_ofDividerAtIndex(position, index as isize),
                );
            }
        });
        true
    }

    /// Un-maximizes whichever pane in this window is maximized, if one is.
    ///
    /// Called before anything that changes the tree. A maximized pane's saved positions
    /// describe the splits as they are now; a split added or removed underneath them would
    /// restore the wrong dividers, and a pane left flagged over a layout that no longer
    /// matches is a pane nothing can un-maximize.
    fn restore_maximized_in_window(&self) {
        for pane in self.panes_in_window() {
            if pane.restore_maximized() {
                // At most one pane in a window is ever maximized: maximizing takes the
                // whole tab, so there is nothing left for a second one to take.
                break;
            }
        }
    }

    /// Whether this pane holds the window's keyboard focus.
    fn is_key_pane(&self) -> bool {
        self.window()
            .and_then(|window| window.firstResponder())
            .is_some_and(|responder| {
                responder
                    .downcast_ref::<TerminalView>()
                    .is_some_and(|pane| std::ptr::eq(pane, self))
            })
    }

    /// Delivers one key to the open panel. Returns whether it was consumed; `false` means
    /// §6.2's unhandled chord, which closed the panel and now belongs to the session.
    fn on_overlay_key(&self, event: &NSEvent) -> bool {
        let Some(key) = overlay_key_of(event) else {
            return false;
        };
        let mods = overlay_mods_of(event);
        let (outcome, action) =
            self.ivars()
                .renderer
                .borrow_mut()
                .overlay_key(key, mods, current_time());
        if let Some(action) = action {
            self.perform_shell_action(action);
        }
        self.flush_setting_change();
        matches!(outcome, mt_gpu::KeyOutcome::Consumed)
    }

    /// Re-reads the settings another window changed. The renderer that made the change
    /// applied it as it went; this is every other one.
    pub(crate) fn adopt_settings(&self) {
        let mut renderer = self.ivars().renderer.borrow_mut();
        renderer.adopt_all_settings();
        let opacity = renderer.window_opacity();
        // `wake_once`, not `note_activity`: the settings window is key while this one is
        // being changed, so every terminal here is unfocused and `Suspended` — it would
        // note the change, render nothing, and hold the old theme until clicked.
        renderer.pacer.wake_once(current_time());
        drop(renderer);
        self.sync_option_policy();
        // After the borrow is dropped: this reaches `sync_layer_background`, which reads
        // the renderer's theme.
        self.sync_window_opacity(opacity);
        // Font size and interface scale both move the cell, and the window's resize
        // lattice is measured in cells.
        self.sync_resize_increments();
        // The divider takes its colours and its band from this pane, and AppKit has no
        // idea either changed: the panes repaint through Metal and the divider would keep
        // the old theme until something else marked it dirty.
        // SAFETY: main thread, and reading the view tree mutates nothing.
        if let Some(split) =
            unsafe { self.superview() }.and_then(|view| view.downcast::<NSSplitView>().ok())
        {
            split.setNeedsDisplay(true);
        }
    }

    /// Tells the other terminals to re-read, if this one just wrote.
    ///
    /// The borrow is taken and dropped inside the condition: `broadcast_settings` re-enters
    /// every view, this one included, and a live `RefMut` here would panic on that
    /// re-entry. Broadcasting back to the originator is deliberate — `adopt_all_settings`
    /// is idempotent, so an "except this one" identity would buy nothing and add a way to
    /// be wrong.
    fn flush_setting_change(&self) {
        if self.ivars().renderer.borrow_mut().took_setting_change() {
            crate::app::broadcast_settings();
        }
    }

    /// The part of a palette command only the window can do.
    fn perform_shell_action(&self, action: mt_gpu::ShellAction) {
        use mt_gpu::ShellAction;
        match action {
            ShellAction::NewTab => {
                if let Some(window) = self.window() {
                    crate::app::open_tab(&window);
                }
            }
            ShellAction::NextTab => {
                if let Some(window) = self.window() {
                    window.selectNextTab(None);
                }
            }
            ShellAction::PreviousTab => {
                if let Some(window) = self.window() {
                    window.selectPreviousTab(None);
                }
            }
            // The palette's row, and `⌘D`'s side: the palette is a second way to reach an
            // action, never a second answer about what it does.
            ShellAction::SplitPane => self.split_terminal(SplitSide::Right),
            // The Find overlay, the same surface `⌘F` toggles. There used to be a
            // second one — a hidden `NSSearchField` in the view — and a window with two
            // text inputs in it has no answer to "where does typing go".
            ShellAction::ShowFind => {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .toggle_overlay(mt_gpu::OverlayKind::Find, current_time());
                self.sync_mouse_moved_events();
            }
            ShellAction::Copy => self.copy_selection(),
            ShellAction::Paste => self.paste_clipboard(),
            // §4's palette row. The requirement that once made settings an overlay, now
            // met by the shell opening the window the spec asked for.
            ShellAction::OpenSettings => {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::settings_window::open_or_focus(mtm);
                }
            }
        }
    }

    fn copy_selection(&self) {
        // Mutable: a selection taller than the viewport is gathered by walking the view
        // over it and putting it back, because the model reads cells by visible row only.
        let Some(text) = self.ivars().renderer.borrow_mut().selected_text() else {
            return;
        };
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: AppKit initializes this process-wide constant.
        let string_type = unsafe { NSPasteboardTypeString };
        pasteboard.setString_forType(&NSString::from_str(&text), string_type);
    }

    /// `⌘V` while a panel owns the keyboard: the text belongs to its field, not to the
    /// session behind it. Returns whether the panel took it.
    fn paste_into_overlay(&self) -> bool {
        if !self.ivars().renderer.borrow().overlay_has_focus() {
            return false;
        }
        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: AppKit initializes this process-wide constant.
        let string_type = unsafe { NSPasteboardTypeString };
        let Some(text) = pasteboard.stringForType(string_type) else {
            // Nothing to paste, but the chord still belonged to the panel: letting it
            // fall through would close it and paste into the shell.
            return true;
        };
        self.ivars()
            .renderer
            .borrow_mut()
            .overlay_paste(&text.to_string(), current_time());
        true
    }

    fn paste_clipboard(&self) {
        self.insert_from_pasteboard(&NSPasteboard::generalPasteboard());
    }

    /// A drop, wherever it landed.
    ///
    /// This is the one entry point that can arrive while a panel owns the keyboard: a drop
    /// never passes through the key handler, so nothing upstream has had the chance to
    /// claim it the way `paste_into_overlay` claims `⌘V`. The overlay test lives here and
    /// **not** in [`Self::insert_from_pasteboard`] — putting it there would also catch the
    /// palette's own `Paste` command, which `⌘⏎` runs with the panel deliberately left
    /// open, and send the clipboard into the search box the user was typing the command
    /// into.
    fn insert_dropped(&self, pasteboard: &NSPasteboard) -> bool {
        if self.ivars().renderer.borrow().overlay_has_focus() {
            // Unescaped, because a panel's field is a search box and not a shell: the
            // backslashes that keep a name one argument at the prompt would only stop the
            // query matching the name it was taken from.
            if let Some(text) = pasteboard::panel_paste(pasteboard) {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .overlay_paste(&text, current_time());
                return true;
            }
            // Nothing a text field can hold — an image, which `panel_paste` will not
            // materialise. Falling through to the session rather than refusing keeps
            // `draggingEntered:` honest: it answers `Copy` without reading the pasteboard,
            // so a drop it invited must not bounce back off a panel that happens to be up.
        }
        self.insert_from_pasteboard(pasteboard)
    }

    /// Text arriving from outside the terminal — a `⌘V` or a drop — sent to the session.
    /// Returns whether anything was inserted.
    ///
    /// One function for both because they are one question: [`pasteboard::prompt_paste`]
    /// decides what a pasteboard means, and this decides how it reaches the pty. A file
    /// copied in Finder and the same file dragged in therefore behave identically, which
    /// is the point.
    fn insert_from_pasteboard(&self, pasteboard: &NSPasteboard) -> bool {
        let Some(found) = pasteboard::prompt_paste(pasteboard) else {
            return false;
        };
        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        let bytes = match found {
            // As if typed, never bracketed: under bracketed paste a shell takes the run as
            // literal text, and having it read the escaping as characters is the one thing
            // the escaping exists to prevent.
            PromptPaste::Words(words) => words.into_bytes(),
            PromptPaste::Text(text) => keys::encode_paste(&text, renderer.bracketed_paste()),
            // The clipboard held a picture and the disk would not take it. Staying quiet
            // is what would make that indistinguishable from an empty clipboard — `⌘V`
            // pressed, nothing happened, nothing said — so it beeps like any other lost
            // input.
            PromptPaste::Unwritable => {
                objc2_app_kit::NSBeep();
                return false;
            }
        };
        let accepted = renderer.send_input(&bytes, now, false);
        if input_loss_is_audible(accepted, renderer.child_exited()) {
            objc2_app_kit::NSBeep();
        }
        true
    }

    /// Asks the window for `mouseMoved:` while a panel is open, ⌘ is held, or the child
    /// enabled DECSET 1003.
    ///
    /// A window posts them to nobody by default, and for good reason: it is one event per
    /// pointer sample, on the main thread, for the whole life of the window. Two things
    /// here want them — the palette's row highlight and the ⌘-link affordance — so both
    /// are in the condition. Replacing the panel's clause with ⌘'s would only swap which
    /// of the two is broken.
    ///
    /// Three things take the stream away again, and between them they cover every way ⌘
    /// can stop being held: `flagsChanged:` for the ordinary release, the panel closing,
    /// and the window ceasing to be key — `⌘⇥` away with ⌘ still down delivers no
    /// `flagsChanged:` at all, and `NSWindowDidResignKeyNotification` is what covers it
    /// (`sync_window_state` calls this).
    fn sync_mouse_moved_events(&self) {
        let Some(window) = self.window() else { return };
        let panel = self.ivars().renderer.borrow().overlay_has_focus();
        // Asked of the system rather than tracked in an ivar: `flagsChanged:` reaches only
        // the pane holding the keyboard, and every pane in the window needs the answer.
        let armed = link_hover_armed(NSEvent::modifierFlags_class()) && window.isKeyWindow();
        let terminal_motion = self.ivars().renderer.borrow().tracks_mouse_motion();
        let wanted = wants_mouse_moved(panel, armed, terminal_motion);
        if self.ivars().mouse_moved_enabled.replace(Some(wanted)) != Some(wanted) {
            window.setAcceptsMouseMovedEvents(wanted);
        }
        if !panel {
            // The panel's own hover, dropped on the way out, or it would still be lit the
            // next time the panel appears. Independent of the stream: ⌘ can be holding the
            // events on while the panel that lit the row has already closed.
            self.ivars()
                .renderer
                .borrow_mut()
                .overlay_pointer(None, current_time());
        }
        self.sync_link_hover(armed, None);
    }

    /// The ⌘-hover affordance: the underline `set_link_hover` paints, and the pointing
    /// hand that is the *whole* of it on a cell the program underlined itself.
    ///
    /// `at` is the pointer in window coordinates when an event carried one; `None` asks
    /// the system, which is what lets ⌘ going down light the link already under the hand.
    ///
    /// The pane is not assumed to be `self`: this also runs from `flagsChanged:`, which
    /// reaches only the pane holding the keyboard, and in a split the pointer is usually
    /// over another one. `self` is still tried first, and by arithmetic — measured on this
    /// machine, `convertPoint:fromView:` is 17 ns against `hitTest:`'s 1.73 µs, and this is
    /// on the pointer-motion path.
    fn sync_link_hover(&self, armed: bool, at: Option<NSPoint>) {
        let Some(window) = self.window() else { return };
        let target = armed
            .then(|| {
                let in_window =
                    at.unwrap_or_else(|| window.convertPointFromScreen(NSEvent::mouseLocation()));
                let local = self.convertPoint_fromView(in_window, None);
                let pane = if rect_contains(self.bounds(), local) {
                    self.retain()
                } else {
                    window
                        .contentView()
                        .and_then(|content| content.hitTest(in_window))
                        .and_then(|view| view.downcast::<TerminalView>().ok())?
                };
                let cell = pane.cell_at(pane.convertPoint_fromView(in_window, None));
                Some((pane, cell))
            })
            .flatten();
        // One pointer, one underline. The pane that lit it is not always the pane that
        // sees ⌘ released, so the registry hands back whichever one still has a light on.
        if let Some(stale) = crate::app::claim_link_hover(target.as_ref().map(|(pane, _)| &**pane))
        {
            stale.clear_link_hover();
        }
        let Some((pane, cell)) = target else { return };
        let over_link = pane
            .ivars()
            .renderer
            .borrow_mut()
            .set_link_hover(cell, current_time());
        pane.set_link_cursor(over_link);
    }

    /// Puts this pane's hover out, wherever the pointer has gone.
    fn clear_link_hover(&self) {
        self.ivars()
            .renderer
            .borrow_mut()
            .set_link_hover(None, current_time());
        self.set_link_cursor(false);
    }

    /// The pointing-hand cursor, set only when it changes.
    fn set_link_cursor(&self, over_link: bool) {
        if self.ivars().link_cursor.replace(over_link) == over_link {
            return;
        }
        if over_link {
            NSCursor::pointingHandCursor().set();
        } else {
            NSCursor::arrowCursor().set();
        }
    }

    fn device_point(&self, point: NSPoint) -> [f64; 2] {
        let scale = self
            .window()
            .map_or(2.0, |window| window.backingScaleFactor());
        [
            point.x * scale,
            (self.bounds().size.height - point.y) * scale,
        ]
    }

    fn event_grid_location(&self, event: &NSEvent) -> (NSPoint, Option<(u16, u16)>) {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        (point, self.cell_at(point))
    }

    /// The grid cell under a point in this view's own coordinates, or `None` when the
    /// point is outside the grid — which is also how a pointer over another pane reads.
    fn cell_at(&self, point: NSPoint) -> Option<(u16, u16)> {
        let bounds = self.bounds();
        let scale = self
            .window()
            .map_or(2.0, |window| window.backingScaleFactor());
        self.ivars()
            .renderer
            .borrow()
            .grid_cell_at(point.x * scale, (bounds.size.height - point.y) * scale)
    }

    /// Reports a non-left button event, if the child asked for pointer events.
    ///
    /// Carries the same release debt as the left button — a right-drag that ends outside
    /// the grid would otherwise leave button 2 down in the child's model.
    fn report_button(&self, event: &NSEvent, kind: MouseEvent) {
        let iv = self.ivars();
        let button = button_of(event);
        let owed = if kind == MouseEvent::Release {
            iv.release_owed.borrow_mut().take_owed(button)
        } else {
            None
        };
        if let Some(cell) = release_report_cell(self.event_grid_location(event).1, owed) {
            let reported = iv.renderer.borrow_mut().report_mouse(
                kind,
                button,
                cell,
                modifiers_of(event),
                current_time(),
            );
            if reported {
                match kind {
                    MouseEvent::Press => iv.release_owed.borrow_mut().mark_pressed(button, cell),
                    MouseEvent::Drag => iv.release_owed.borrow_mut().note_drag(button, cell),
                    _ => {}
                }
            }
        }
    }

    /// Resolves `automatic` only when a setting or the system input source changes. A
    /// normal key press never touches the settings store or asks AppKit for a layout.
    fn sync_option_policy(&self) {
        let us_layout = self
            .inputContext()
            .and_then(|context| context.selectedKeyboardInputSource())
            // A view can briefly have no input context while it is being attached to a
            // window. Keep the historical policy for that transient state; the input
            // source notification (and `viewDidMoveToWindow`) resolves it afterwards.
            .map_or(true, |source| is_us_input_source_id(&source.to_string()));
        let settings = mt_gpu::settings_store::shared();
        let settings = settings.borrow();
        let left = mt_core::settings::MacosOptionMode::parse(
            &settings.get(mt_core::Field::LeftOption),
        );
        let right = mt_core::settings::MacosOptionMode::parse(
            &settings.get(mt_core::Field::RightOption),
        );
        let iv = self.ivars();
        iv.left_option_mode.set(effective_option_mode(left, us_layout));
        iv.right_option_mode.set(effective_option_mode(right, us_layout));
    }

    /// The common case is two cell reads. CoreGraphics is queried only when the user
    /// deliberately configured the left and right Option keys differently.
    fn option_mode_for_event(&self, event: &NSEvent) -> EffectiveOptionMode {
        if !event.modifierFlags().contains(NSEventModifierFlags::Option) {
            return EffectiveOptionMode::Native;
        }
        let iv = self.ivars();
        let left_mode = iv.left_option_mode.get();
        let right_mode = iv.right_option_mode.get();
        if left_mode == right_mode {
            return left_mode;
        }
        let left_down = CGEventSource::key_state(
            CGEventSourceStateID::CombinedSessionState,
            LEFT_OPTION_KEY_CODE,
        );
        let right_down = CGEventSource::key_state(
            CGEventSourceStateID::CombinedSessionState,
            RIGHT_OPTION_KEY_CODE,
        );
        option_side_policy(left_down, right_down, left_mode, right_mode)
    }

    /// Hands a key event to the input method, returning true when it was consumed.
    ///
    /// Text keys only. Once a composition is open every key belongs to it — including
    /// Return, which commits rather than sending a carriage return — so marked text
    /// overrides the editing-key exclusion.
    fn route_through_input_method(&self, event: &NSEvent, option_mode: EffectiveOptionMode) -> bool {
        let composing = !self.ivars().marked_text.borrow().is_empty();
        if !text_input_owns_key(
            composing,
            event.modifierFlags(),
            event.keyCode(),
            option_mode,
        ) {
            return false;
        }
        let Some(context) = self.inputContext() else {
            return false;
        };
        context.handleEvent(event)
    }

    fn on_key(&self, event: &NSEvent, option_mode: EffectiveOptionMode) {
        let flags = event.modifierFlags();
        let mods = Modifiers {
            control: flags.contains(NSEventModifierFlags::Control),
            option: flags.contains(NSEventModifierFlags::Option),
            shift: flags.contains(NSEventModifierFlags::Shift),
            command: flags.contains(NSEventModifierFlags::Command),
        };
        let chars = event
            .charactersIgnoringModifiers()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let key_code = event.keyCode();

        // `⌘K` clears the screen and the scrollback, the way every terminal binds it.
        // Straight through rather than via the palette: §6.3's second-`⏎` guards a row
        // that can be landed on by accident, and a chord is not an accident.
        if mods.command
            && !mods.control
            && !mods.option
            && !mods.shift
            && chars.eq_ignore_ascii_case("k")
        {
            self.ivars()
                .renderer
                .borrow_mut()
                .clear_screen(current_time());
            return;
        }

        // `⌘+`/`⌘=`, `⌘-` and `⌘0` grow, shrink and reset the grid font — every browser's
        // and terminal's binding. Not a palette action: nothing else in this app reaches
        // font size, so there is no toggle here to guard.
        if let Some(chord) = font_size_chord(&chars, mods) {
            self.apply_font_size_chord(chord);
            return;
        }

        // `⌘⇧P` and `⌘F` before anything else, including before the open panel: they are
        // how it closes as well as how it opens.
        //
        // `⌘,` is not here any more. Settings is a window, and the menu owns that chord —
        // it has to, because a chord handled in this method is unreachable the moment a
        // window that is not a terminal becomes key.
        //
        // The design gives `⌘K` to the palette. Here it clears, because
        // that is the binding people arrive with, and the palette takes `⌘⇧P`.
        if mods.command && !mods.control && !mods.option {
            let kind = if mods.shift && chars.eq_ignore_ascii_case("p") {
                Some(mt_gpu::OverlayKind::Palette)
            } else if !mods.shift && chars.eq_ignore_ascii_case("f") {
                // `⌘F` — the find panel. Same toggle path as the other two, so a second
                // press closes it.
                Some(mt_gpu::OverlayKind::Find)
            } else {
                None
            };
            if let Some(kind) = kind {
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .toggle_overlay(kind, current_time());
                self.sync_mouse_moved_events();
                return;
            }
        }

        // `⌘V` into an open panel's field. Before `on_overlay_key`, which has no
        // clipboard and would pass the chord through — closing the panel and pasting
        // into the shell behind it.
        if mods.command
            && !mods.control
            && !mods.option
            && !mods.shift
            && chars.eq_ignore_ascii_case("v")
            && self.paste_into_overlay()
        {
            return;
        }

        // Everything else reaches the panel first while it has the keyboard — that is
        // what makes `⌘⏎` and `⌘↑↓` mean what §6.2 says they mean rather than being
        // eaten by the session's own bindings below. `perform_key_equivalent:` claims
        // those chords, so this arm is the only place they can be intercepted.
        if self.ivars().renderer.borrow().overlay_has_focus() && self.on_overlay_key(event) {
            return;
        }

        // ⌘G / ⇧⌘G walk the matches. Handled before the palette check below so the
        // shifted form is not read as a plain ⌘G with a stray modifier.
        if mods.command && !mods.control && !mods.option && chars.eq_ignore_ascii_case("g") {
            self.step_match(if mods.shift { -1 } else { 1 });
            return;
        }

        // `⌘D` is iTerm2's split and the habit most people arrive with. `⌘⇧D` is iTerm2's
        // *horizontal* split, which this app does not have yet, so it keeps making the
        // side-by-side one — a chord that does nothing is worse than one that does the
        // near thing, and this is the arm the horizontal-split task splits in two.
        if mods.command && !mods.control && !mods.option && chars.eq_ignore_ascii_case("d") {
            self.split_terminal(SplitSide::Right);
            return;
        }

        // Split Left has no chord in Ghostty or Warp either, and none here: the File menu
        // is where it lives.

        // No `⌘T` arm. New Tab is a File menu item with its own target and this chord as
        // its key equivalent; the claim in `performKeyEquivalent:` went with this arm, so
        // the menu item is what runs. Measured through `NSApp.sendEvent:`: one press, one
        // tab.
        if mods.command && mods.shift && !mods.control && !mods.option && chars == "]" {
            if let Some(window) = self.window() {
                window.selectNextTab(None);
            }
            return;
        }

        if mods.command && mods.shift && !mods.control && !mods.option && chars == "[" {
            if let Some(window) = self.window() {
                window.selectPreviousTab(None);
            }
            return;
        }

        // `⌘1`…`⌘9`, the tab by position. Above `tab_step` rather than below it only
        // because they are the same family; the two cannot both match.
        if let Some(target) = goto_tab(&chars, mods) {
            self.select_tab(target);
            return;
        }

        // `⌃⇥` and `⌃⇧⇥` do the same as the two chords above — Warp's pairing beside the
        // macOS one, not instead of it. See `tab_step` for what claiming them costs a TUI.
        if let Some(step) = tab_step(key_code, mods) {
            if let Some(window) = self.window() {
                if step > 0 {
                    window.selectNextTab(None);
                } else {
                    window.selectPreviousTab(None);
                }
            }
            return;
        }

        // `⌘]` and `⌘[` move between panes, the way `⌘⇧]` and `⌘⇧[` above move between
        // tabs. iTerm2's pairing, and the one this app committed to the moment it gave the
        // shifted brackets to tabs. Cyclic rather than directional (⌘⌥ and an arrow):
        // splitting is vertical-only, so there is no pane above or below any other, and a
        // binding that promised one would have nothing to do three quarters of the time.
        if mods.command
            && !mods.control
            && !mods.option
            && !mods.shift
            && (chars == "]" || chars == "[")
        {
            self.focus_pane(if chars == "]" { 1 } else { -1 });
            return;
        }

        // `⌘⌥` and an arrow move the keyboard by direction, next to the cyclic pair above
        // rather than instead of it. Before the encoding path below: `⌘⌥←` used to pass
        // `is_command_editing_shortcut` and reach the child as Ctrl-A.
        if let Some(direction) = focus_direction(key_code, mods) {
            self.focus_pane_toward(direction);
            return;
        }

        // No `⌘F` arm here. The overlay toggle above claims it, unshifted; this one
        // took *any* shift state and opened the legacy search field, so `⌘⇧F` fell past
        // the toggle and landed on a second input surface nothing documented.

        // The binding and the palette's `copy selection` are the same call — the palette
        // is a second way to reach an action, never a second implementation of it.
        if mods.command && !mods.control && !mods.option && chars.eq_ignore_ascii_case("c") {
            self.copy_selection();
            return;
        }

        if mods.command && !mods.control && !mods.option && chars.eq_ignore_ascii_case("v") {
            self.paste_clipboard();
            return;
        }

        if mods.command
            && !mods.control
            && !mods.option
            && matches!(key_code, keys::vk::UP | keys::vk::DOWN)
        {
            let now = current_time();
            let iv = self.ivars();
            let direction = if key_code == keys::vk::UP { -1 } else { 1 };
            iv.renderer.borrow_mut().focus_command(direction, now);
            return;
        }

        // `⌘⇧↩` before the fold below, which takes `⌘⏎` and never looked at shift — the two
        // chords were one until this arm went in.
        if is_maximize_chord(key_code, mods) {
            self.toggle_maximized();
            return;
        }

        if mods.command
            && !mods.control
            && !mods.option
            && !mods.shift
            && key_code == keys::vk::RETURN
        {
            let now = current_time();
            self.ivars().renderer.borrow_mut().toggle_focused_fold(now);
            return;
        }

        // Shift+PageUp/PageDown page this terminal's own scrollback; ⌘Home/⌘End jump to
        // an edge of it. Plain PageUp/PageDown/Home/End are untouched — they fall through
        // to `encode_with_cursor_mode` below exactly as before, still headed for the
        // child through `named_key_sequence`.
        //
        // A program running the mouse gets the same deference the wheel already gives it
        // in `scrollWheel:` above — the terminal's own history is not what a
        // mouse-tracking full-screen program wants moved. This falls through rather than
        // returning, so the chord still reaches the child as whatever
        // `encode_with_cursor_mode` builds for it (nothing, for the two ⌘ chords, since a
        // Command combo never encodes outside the four text-editing keys).
        if let Some(scroll_key) = scroll_history_key(key_code, mods)
            && !self.ivars().renderer.borrow().mouse_tracking_active()
        {
            let now = current_time();
            let mut renderer = self.ivars().renderer.borrow_mut();
            match scroll_key {
                // A keyboard page is a discrete event with no journey of its own to
                // follow — the same shape as a wheel notch, which is why the wheel's own
                // `!precise` arm above reaches for `scroll_glide` too.
                ScrollHistoryKey::PageUp => {
                    let page = scroll_page_lines(renderer.layout().rows);
                    renderer.scroll_glide(page, now);
                }
                ScrollHistoryKey::PageDown => {
                    let page = scroll_page_lines(renderer.layout().rows);
                    renderer.scroll_glide(-page, now);
                }
                // The palette's "jump to the top" (`Action::ScrollToTop`) glides to an
                // absolute position rather than landing at once; this matches that feel
                // rather than inventing a second one for the same destination.
                // `scroll_glide` only takes a delta, not a target, but a delta at least
                // as large as the scrollback clamps to the top from wherever the
                // viewport already was.
                ScrollHistoryKey::Top => {
                    let max = renderer.scrollback_lines();
                    renderer.scroll_glide(max, now);
                }
                // The palette's "jump to the bottom" (`Action::ScrollToBottom`) lands at
                // once, and this is that same call.
                ScrollHistoryKey::Bottom => renderer.scroll_to_bottom(now),
            }
            // Either edge, or no scrollback at all under a full-screen program: nothing
            // to report, the same silence `focus_pane` uses when there is no other pane
            // to move to — not `⌘G`'s beep, which is for a search that could have found
            // a match elsewhere and did not.
            return;
        }

        let (application_cursor, application_keypad, newline_mode, keyboard) = {
            let renderer = self.ivars().renderer.borrow();
            let keyboard = renderer.keyboard_protocol();
            (
                renderer.application_cursor(),
                renderer.application_keypad(),
                renderer.newline_mode(),
                keys::KeyboardProtocol {
                    kitty_flags: keyboard.kitty_flags(),
                    modify_other_keys: keyboard.modify_other_keys(),
                },
            )
        };
        // The fourth mode, and the only one that can change what a *text* key sends: a
        // program that pushed kitty flags or set `modifyOtherKeys` asked for its keys
        // unambiguously encoded. Both are zero until one does, and `encode_with_keyboard`
        // is then the legacy encoder byte for byte.
        // Shortcut matching above uses the physical Option flag. Only the terminal
        // encoder gets the resolved policy: native Option text must use AppKit's
        // layout-produced characters and must never acquire an Escape prefix. Editing
        // keys and multi-modifier chords remain terminal keys even in native mode.
        let terminal_mods = terminal_modifiers(mods, option_mode, key_code);
        let native_chars;
        let encoded_chars = if mods.option && !terminal_mods.option {
            native_chars = event.characters().map(|s| s.to_string()).unwrap_or_default();
            native_chars.as_str()
        } else {
            chars.as_str()
        };
        let Some(bytes) = keys::encode_with_keyboard(
            key_code,
            encoded_chars,
            terminal_mods,
            application_cursor,
            application_keypad,
            newline_mode,
            keyboard,
        ) else {
            return;
        };

        let now = current_time();
        let text_deletion = keys::is_text_deletion(key_code, terminal_mods);
        let mut renderer = self.ivars().renderer.borrow_mut();
        let accepted = renderer.send_input(&bytes, now, text_deletion);
        if input_loss_is_audible(accepted, renderer.child_exited()) {
            objc2_app_kit::NSBeep();
        }
    }

    /// Starts the animation clock, so the epoch is the first visible frame rather than
    /// process start.
    pub fn start_clock(&self) {
        self.start_clock_in(None);
    }

    /// As [`Self::start_clock`], with the directory the new shell should start in.
    ///
    /// The caller passes the *splitting* pane's `cwd`, which OSC 7 keeps current. `None`
    /// falls back to `$HOME` — see [`mt_gpu::Renderer::start_session_in`].
    pub fn start_clock_in(&self, cwd: Option<&std::path::Path>) {
        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        renderer.start_clock(now);
        renderer.motion_enabled = !reduce_motion();
        renderer.pacer.note_activity(now);
        drop(renderer);
        self.ivars().renderer.borrow_mut().start_session_in(cwd);
        self.start_model_pump();
    }

    /// Where this pane's shell currently is, for a new pane to inherit.
    pub fn session_cwd(&self) -> Option<String> {
        self.ivars()
            .renderer
            .borrow()
            .session_cwd()
            .map(str::to_owned)
    }

    /// A presentation-independent main-runloop pump. CADisplayLink stops when a window
    /// is fully offscreen; without this, a hidden `yes` fills the bounded queue and
    /// blocks the child indefinitely. At 20 Hz the worst-case parser budget is 4% of
    /// one core under a flood, and an idle tick is just a lock/atomic check.
    fn start_model_pump(&self) {
        if self.ivars().model_pump_started.replace(true) {
            return;
        }
        self.schedule_model_pump();
    }

    fn schedule_model_pump(&self) {
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(pumpSession),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.05f64,
            ];
        }
    }

    fn on_model_pump(&self) {
        // A delayed selector retains its target. Stop the chain as soon as the view is
        // detached so a closed terminal can deallocate and drop its Session/PTY.
        if !self.ivars().model_pump_started.get() || self.window().is_none() {
            self.ivars().model_pump_started.set(false);
            return;
        }
        // The pane count is read before the borrow: `panes_in_window` walks the view tree,
        // and doing that with the renderer borrowed is how this file has re-entered itself
        // before.
        let owns_caret = pane_owns_caret(self.is_key_pane(), self.panes_in_window().len());
        let terminal_focused = owns_caret && self.window().is_some_and(|window| window.isKeyWindow());
        let rang;
        let opacity;
        let settings_changed;
        {
            let now = current_time();
            let mut renderer = self.ivars().renderer.borrow_mut();
            renderer.poll_session(now);
            // Only a change wakes the pacer — an unfocused pane whose caret is parked and
            // still has no reason to hold frames open.
            if renderer.set_pane_focused(owns_caret, now) {
                renderer.pacer.wake_once(now);
            }
            renderer.report_focus(terminal_focused, now);
            self.close_if_child_exited(&renderer);
            // Taken inside the borrow and performed outside it: `NSBeep` and
            // `requestUserAttention:` are AppKit calls that can turn the run loop, and
            // this file has re-entered itself through a live `RefMut` before. Every pane
            // pumps here — `start_model_pump` runs for the life of the session — so this
            // is the one site the bell needs (`R9e-05`).
            rang = renderer.take_bell();
            // The `$EDITOR` route: `poll_settings_file` re-applies every row inside the
            // renderer and tells nobody, so this compare is the only thing that carries a
            // live `window.opacity` edit out to `isOpaque` and the window. A plain `f64`
            // test against the value already applied — no AppKit call on the pump.
            opacity = renderer.window_opacity();
            settings_changed = renderer.took_setting_change();
        }
        self.ring_bell(rang);
        // Includes `$EDITOR` reloads. The first renderer that observes the shared file
        // stamp broadcasts after dropping its borrow, so every tab applies the same
        // document and refreshes its cached Option policy.
        if settings_changed {
            crate::app::broadcast_settings();
        }
        if (self.ivars().window_opacity.get() - opacity).abs() >= f64::EPSILON {
            self.sync_window_opacity(opacity);
        }
        // PTY output may have toggled DECSET 1003 in this pump.
        self.sync_mouse_moved_events();
        self.sync_window_title();
        // Here rather than only on a focus change, because a tab bar is not built until a
        // run loop turn *after* the group forms — a window that becomes key in the same turn
        // it is tabbed finds no bar and would never look again. `install` gates itself on the
        // group being two windows deep and on not having succeeded for this window already,
        // so the steady state is one `tabGroup` call per pump and no view walk at all.
        if let Some(window) = self.window() {
            crate::tabmenu::install(&window);
        }
        self.schedule_model_pump();
    }

    /// Arms `MT_RUN_SECONDS`, if set.
    pub fn arm_bring_up_deadline(&self) {
        let Some(seconds) = self.ivars().run_seconds else {
            return;
        };
        self.ivars().start_wall.set(current_time());
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(bringUpDeadline),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: seconds,
            ];
        }
    }

    /// Starts the frame loop. Must be called **after** the window is on screen.
    ///
    /// A `CAMetalDisplayLink` binds to its layer's current display. Called from
    /// `viewDidMoveToWindow` — which runs during `setContentView`, before the window
    /// has a screen — it can bind to no display and never fire. Measured: 0 ticks in
    /// 6 s.
    pub fn start_display_link(&self) {
        let iv = self.ivars();
        if iv.link.borrow().is_some() || self.window().is_none() {
            return;
        }
        let link = CAMetalDisplayLink::initWithMetalLayer(CAMetalDisplayLink::alloc(), &iv.layer);
        let delegate: &ProtocolObject<dyn CAMetalDisplayLinkDelegate> =
            ProtocolObject::from_ref(self);
        link.setDelegate(Some(delegate));
        // One frame gives this lightweight renderer the lowest input-to-photon latency;
        // Apple only permits 1.0 or 2.0 here.
        link.setPreferredFrameLatency(1.0);

        // Ask for the panel's full rate.
        //
        // The generic CADisplayLink previously settled at 60 Hz on this MacBook's
        // ProMotion panel. The Metal-specific link follows this range and reaches the
        // panel's full rate. The pacer still prevents command encoding and presentation
        // when the terminal is idle; while active, the higher ceiling provides twice as
        // many presentation opportunities.
        //
        // Keep the lower bound flexible so the system may save power when appropriate;
        // maximum and preferred still request the panel's full rate. A measured fixed
        // 120...120 range did not eliminate the occasional 60 Hz ProMotion interval.
        *iv.link.borrow_mut() = Some(link.clone());
        self.sync_frame_rate_range();
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
    }

    /// Asks the link for the rate of the display the window is actually on.
    ///
    /// Re-applied whenever the window changes screen: a laptop docked to a 60 Hz panel
    /// and then undocked onto its own 120 Hz one would otherwise stay capped at the
    /// rate it saw at startup, which is the wrong half of the difference to keep.
    fn sync_frame_rate_range(&self) {
        let Some(link) = self.ivars().link.borrow().clone() else {
            return;
        };
        let panel = self
            .window()
            .and_then(|window| window.screen())
            .map_or(0, |screen| screen.maximumFramesPerSecond()) as f32;
        if panel <= 0.0 {
            return;
        }
        // §8's Frame cap: `display` follows the panel, which is the default; a number
        // asks for that rate and never for more than the panel can give.
        let refresh = self
            .ivars()
            .renderer
            .borrow()
            .frame_cap
            .map_or(panel, |cap| cap.min(panel));
        link.setPreferredFrameRateRange(CAFrameRateRange {
            minimum: 30.0_f32.min(refresh),
            maximum: refresh,
            preferred: refresh,
        });
        if self.ivars().last_refresh.replace(refresh) != refresh {
            eprintln!("mt-shell: display link asking for up to {refresh} Hz");
        }
    }

    fn observe_window(&self) {
        let center = NSNotificationCenter::defaultCenter();
        // `viewDidMoveToWindow` can fire more than once. Selector registrations stack,
        // so clear the previous window's notifications before observing the new one.
        unsafe { center.removeObserver(self.as_ref()) };
        let Some(window) = self.window() else { return };
        let names = [
            "NSWindowDidBecomeKeyNotification",
            "NSWindowDidResignKeyNotification",
            "NSWindowDidChangeOcclusionStateNotification",
            "NSWindowDidChangeScreenNotification",
            "NSWindowWillCloseNotification",
        ];
        for name in names {
            unsafe {
                center.addObserver_selector_name_object(
                    self.as_ref(),
                    if name == "NSWindowWillCloseNotification" {
                        sel!(windowWillClose:)
                    } else {
                        sel!(windowStateChanged:)
                    },
                    Some(&NSString::from_str(name)),
                    Some(&window),
                );
            }
        }
        unsafe {
            center.addObserver_selector_name_object(
                self.as_ref(),
                sel!(keyboardInputSourceChanged:),
                Some(NSTextInputContextKeyboardSelectionDidChangeNotification),
                None,
            );
        }
        self.sync_option_policy();
        self.sync_window_state();
    }

    /// Breaks the display-link/target retain cycle and stops callbacks owned by the
    /// window. The pending model-pump selector may retain the view for at most one
    /// final tick, but the flag makes that tick terminate instead of scheduling again.
    ///
    /// Then it ends the session, because this is the one place both close paths pass
    /// through — `windowWillClose:` and `close_pane` — and the child has to be hung up on
    /// in both. Waiting for the view to deallocate works only for the pane path: a window
    /// is `releasedWhenClosed = false` and Rust still owns it, so its content view, its
    /// `Renderer` and its `Session` outlive the close, and the shell with them. Measured
    /// before the change: closing a window left its shells and their pty fds running for
    /// as long as the app did.
    ///
    /// Last, deliberately: nothing may still be scheduled to reach a renderer whose
    /// session has just gone, and the frame callback and the model pump are both stopped
    /// above.
    fn teardown_window_runtime(&self) {
        let iv = self.ivars();
        iv.model_pump_started.set(false);
        if let Some(link) = iv.link.borrow_mut().take() {
            link.invalidate();
        }
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(self.as_ref()) };
        iv.renderer.borrow_mut().close_session();
    }

    fn sync_window_state(&self) {
        let Some(window) = self.window() else { return };
        let iv = self.ivars();
        let owns_caret = pane_owns_caret(self.is_key_pane(), self.panes_in_window().len());
        let now = current_time();
        let mut renderer = iv.renderer.borrow_mut();
        renderer.pacer.set_key(window.isKeyWindow());
        renderer.pacer.set_occluded(!is_window_visible(&window));
        // One frame owed, not merely noted. A window uncovered while another app or the
        // settings panel holds focus is visible and not key, which is `Suspended` — it
        // would come back on screen showing whatever it was showing when it went away.
        renderer.pacer.wake_once(now);
        renderer.report_focus(window.isKeyWindow() && owns_caret, now);
        drop(renderer);
        // `⌘⇥` away holds ⌘ down across the switch, so no `flagsChanged:` ever arrives to
        // take the pointer stream back down. Resigning key is the edge that does.
        self.sync_mouse_moved_events();
    }

    /// Puts the focused pane's title on the window — which is also its tab's label, so one
    /// call answers both.
    ///
    /// Driven from the 20 Hz model pump, not the frame path: the pump is the one tick that
    /// runs whatever the window's presentation state is, so a background window's tab is
    /// labelled correctly for `⌘\``, and 50 ms after a program sets a title reads as
    /// instant. A pane-focus change needs no trigger of its own for the same reason.
    ///
    /// The unchanged path is one `str` compare and no allocation; only a title that
    /// actually differs allocates, and only then does AppKit hear about it.
    ///
    /// The foreground-process tier of `window_title` is `None` here for now:
    /// `mt_core::pty::foreground_process_name` needs the pty master fd, and neither
    /// `Renderer` nor `Session` exposes one. When it can be asked, it must be asked on a
    /// *change of foreground process*, never per pump — the OSC 133 phase edge the session
    /// already parses (Input → Output is a command starting) is that event, with a coarse
    /// timer only as the backstop for a shell with no integration; two syscalls per command
    /// against 20 a second is the whole of the difference.
    fn sync_window_title(&self) {
        let iv = self.ivars();
        let Some(window) = self.window() else { return };
        // The renderer borrow ends before AppKit is touched: `setTitle:` on a tabbed window
        // lays out the tab bar, and that path comes back through `resize_drawable`, which
        // borrows the renderer again.
        let wanted = {
            let renderer = iv.renderer.borrow();
            let last = iv.last_title.borrow();
            let folder = renderer
                .session_cwd()
                .and_then(|cwd| folder_label(cwd, home_dir()));
            match title_update(
                self.is_key_pane(),
                renderer.title(),
                None,
                folder,
                last.as_deref(),
            ) {
                TitleUpdate::Unchanged => return,
                TitleUpdate::Forget => None,
                TitleUpdate::Set(title) => Some(title.to_owned()),
            }
        };
        let Some(wanted) = wanted else {
            iv.last_title.borrow_mut().take();
            return;
        };
        let next = NSString::from_str(&wanted);
        // Cached before the call, not after: should `setTitle:` ever come back through here,
        // a cache still holding the old title would agree to set it again.
        *iv.last_title.borrow_mut() = Some(wanted);
        window.setTitle(&next);
    }

    fn on_frame(&self, update: &CAMetalDisplayLinkUpdate) {
        let iv = self.ivars();
        iv.ticks.set(iv.ticks.get() + 1);

        if !iv.sized.get() {
            return;
        }

        // Apple defines this as the animation timestamp for a CAMetalDisplayLink
        // update. It stays correct when ProMotion changes cadence dynamically.
        let now = update.targetPresentationTimestamp();
        let nominal = 1.0 / f64::from(iv.last_refresh.get().max(1.0));
        let previous = iv.last_timestamp.replace(now);
        let frame_dt = display_frame_delta(previous, now, nominal);
        let first = if iv.first_timestamp.get() == 0.0 {
            iv.first_timestamp.set(now);
            now
        } else {
            iv.first_timestamp.get()
        };
        let warmed_up = now - first >= 0.5;
        if warmed_up {
            if iv.steady_first_timestamp.get() == 0.0 {
                iv.steady_first_timestamp.set(now);
            }
            iv.steady_ticks.set(iv.steady_ticks.get() + 1);
            let interval = now - previous;
            iv.max_interval.set(iv.max_interval.get().max(interval));
            if interval > nominal * 1.5 {
                iv.long_intervals.set(iv.long_intervals.get() + 1);
                if iv.log_long {
                    eprintln!(
                        "mt-shell: long interval {:.2} ms at t+{:.3}s",
                        interval * 1_000.0,
                        now - first
                    );
                }
            }
        }

        // Ahead of the renderer borrow below, and deliberately: `setContentSize:` runs
        // `resize_drawable` synchronously and that borrows the renderer too.
        if warmed_up
            && let Some((dw, dh)) = iv.resize_test
            // A frame behind `MT_SELECT_TEST`, when that is set too: the selection has to
            // exist before the rewrap for the rewrap to say anything about it.
            && (iv.select_test.is_none() || iv.select_test_armed.get())
            && !iv.resize_test_armed.replace(true)
            && let Some(window) = self.window()
        {
            let grid = |r: &Renderer| (r.layout().cols, r.layout().rows);
            let (before, grid_before) = {
                let r = iv.renderer.borrow();
                (r.selection_lines(), grid(&r))
            };
            let bounds = self.bounds().size;
            window.setContentSize(NSSize::new(
                (bounds.width + dw).max(200.0),
                (bounds.height + dh).max(120.0),
            ));
            let (after, grid_after) = {
                let r = iv.renderer.borrow();
                (r.selection_lines(), grid(&r))
            };
            println!(
                "resize {dw:+}x{dh:+} pt: grid {grid_before:?} -> {grid_after:?}, \
                 selection {before:?} -> {after:?}"
            );
        }

        // Also ahead of the renderer borrow: the split relays out the pane, which reaches
        // `resize_drawable` and borrows the renderer too.
        //
        // `MT_SPLITS` cannot stand in for this. It splits before the first frame, and the
        // defect under test is what a *geometry change with a frame already in the layer*
        // leaves on screen — so the split has to happen after warm-up, exactly as the
        // user's `⌘D` does.
        // Armed once per *process*, not per view: the pane the split creates is another
        // `TerminalView` reading the same environment, and a per-view latch had every new
        // pane split again — measured, it ran 1200 pt down to 0 pt in ten steps.
        if warmed_up
            && iv.split_test
            && !SPLIT_TEST_FIRED.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let width_before = self.bounds().size.width;
            self.split_terminal(SplitSide::Right);
            println!(
                "split right: pane {width_before:.0} -> {:.0} pt",
                self.bounds().size.width
            );
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }

        let mut renderer = iv.renderer.borrow_mut();
        if iv.force_active {
            // Occlusion and key state gate ahead of everything else, so the override
            // has to clear them, not just mark the frame dirty.
            renderer.pacer.set_occluded(false);
            renderer.pacer.set_key(true);
            renderer.pacer.note_activity(now);
        }
        // Synthetic trackpad drag, through the entry point a real gesture uses, so the
        // measurement covers the path that actually runs. The distance uses the same
        // display interval as the animation state, so 60 and 120 Hz cover equal ground
        // over equal wall-clock time.
        if warmed_up
            && let Some((rate, after)) = iv.scroll_test
            // `@<seconds>` holds the drag off until that far into the run. Without it the
            // scroll starts at warm-up and a TUI launched by the shell never gets seen:
            // measured, at t+7 s the view was already 60 lines back in history while
            // Claude Code was still drawing. What #63 is about is the scroll that happens
            // *after* such a program exits, and that needs the delay to be reachable.
            && now - first >= after
            && !renderer.scroll_drag(rate * frame_dt, now)
        {
            // Reached the oldest line: start over, so the run keeps measuring
            // scrolling rather than measuring a stuck viewport.
            renderer.scroll_to_bottom(now);
        }

        // Synthetic held drag, armed once the display has settled: open a selection in the
        // middle of the grid and leave a pointer parked outside it. Everything after this
        // is the path a real drag takes.
        if warmed_up
            && let Some(points) = iv.select_test
            && !iv.select_test_armed.replace(true)
        {
            let layout = *renderer.layout();
            renderer.begin_selection((0, layout.rows / 2), now);
            // Zero parks no pointer at all: a selection and nothing dragging it, which is
            // how "does an ordinary scroll still clear the selection?" gets asked on its
            // own rather than through an autoscroll that is also moving the view.
            if points != 0.0 {
                let top = layout.pad_y;
                let bottom = top + f64::from(layout.rows) * layout.cell_h;
                let y = if points < 0.0 { top } else { bottom } + points * layout.scale;
                iv.autoscroll_from.set(Some([layout.pad_x + 1.0, y]));
            }
        }

        // A selection drag held past the edge of the grid. Driven from here and not from
        // `mouseDragged:` because a hand that has stopped moving stops sending events
        // while still asking the view to keep going — and this is the callback the app
        // already has, so no timer is added for it. `frame_dt` makes 60 Hz and 120 Hz
        // cover the same ground per second, the way `MT_SCROLL_TEST` above does.
        //
        // Not gated on `mouse_tracking_active`: `selection_dragging` is only ever set on
        // the path where `report_mouse` declined the drag, so a program running the mouse
        // never reaches here — the same reasoning `mouseDragged:` already carries.
        if let Some(pointer) = iv.autoscroll_from.get() {
            let rate = autoscroll_lines_per_second(renderer.grid_overshoot(pointer[1]));
            if rate != 0.0 {
                renderer.autoscroll_selection(rate * frame_dt, pointer[0], now);
            }
        }

        renderer.poll_session(now);
        self.close_if_child_exited(&renderer);
        // OSC 52: the child asked for something to be put on the pasteboard. Only a
        // write is honoured — `mt-core` never answers a read, so nothing here can leak
        // the clipboard back to a program that merely has the tty.
        if let Some(text) = renderer.take_clipboard_request() {
            let pasteboard = NSPasteboard::generalPasteboard();
            pasteboard.clearContents();
            let string_type = unsafe { NSPasteboardTypeString };
            pasteboard.setString_forType(&NSString::from_str(&text), string_type);
        }
        // J9: `OSC 9` / `OSC 777` asked for a desktop notification. The core parsed it;
        // this is the only place that can post one.
        if let Some(notification) = renderer.take_notification() {
            post_desktop_notification(&notification);
        }
        // CAMetalDisplayLink already owns this update's drawable. Prepare immediately
        // and commit before its targetTimestamp deadline; keeping this CPU section
        // small is what preserves the one-frame latency requested above.
        let Some(cpu_start) = renderer.prepare_frame(now, frame_dt) else {
            return;
        };

        let drawable = update.drawable();
        renderer.encode_frame(now, cpu_start, &drawable, mt_gpu::Present::OnCommandBuffer);
        iv.submitted.set(iv.submitted.get() + 1);
    }

    /// Prints what the bring-up run measured, then quits.
    ///
    /// `submitted` versus `ticks` is the pacer's report card: the display link keeps
    /// firing on an idle terminal, and the gap is every frame we did not burn.
    fn report_and_stop(&self, now: f64) {
        let iv = self.ivars();
        let elapsed = (now - iv.start_wall.get()).max(f64::EPSILON);
        let (submitted, ticks) = (iv.submitted.get(), iv.ticks.get());
        let steady_ticks = iv.steady_ticks.get();
        let presentation_span = iv.last_timestamp.get() - iv.steady_first_timestamp.get();
        let cadence_hz = if steady_ticks > 1 && presentation_span > 0.0 {
            steady_ticks.saturating_sub(1) as f64 / presentation_span
        } else {
            0.0
        };
        println!(
            "elapsed {elapsed:.3}s · display link {ticks} ticks \
             ({:.1}/s wall · {cadence_hz:.1} Hz steady · {} long · {:.2} ms max) · \
             submitted {submitted} frames ({:.1} Hz) · skipped {}",
            ticks as f64 / elapsed,
            iv.long_intervals.get(),
            iv.max_interval.get() * 1_000.0,
            submitted as f64 / elapsed,
            ticks.saturating_sub(submitted),
        );
        {
            let r = iv.renderer.borrow();
            println!("{}", r.hud.summary());
            let (max_rewrites, repaints, batches) = r.repaint_stats();
            let cells = r.layout().cell_count();
            println!(
                "repaint gate: {batches} updates, largest rewrote {max_rewrites} of {cells} cells \
                 ({:.0}%), {repaints} suppressed",
                max_rewrites as f64 / cells.max(1) as f64 * 100.0
            );
            if iv.select_test.is_some() {
                match r.selection_lines() {
                    Some((first, last, rows)) => println!(
                        "selection: absolute lines {first}..={last} ({} lines, {rows} on screen), \
                         history {} lines back",
                        last - first + 1,
                        r.view_lines_back(),
                    ),
                    None => println!("selection: none"),
                }
            }
        }
        if let Some(w) = self.window() {
            println!(
                "state: key={} visible={} cadence={:?}",
                w.isKeyWindow(),
                is_window_visible(&w),
                iv.renderer.borrow().pacer.cadence(now),
            );
        }
        use std::io::Write;
        let _ = std::io::stdout().flush();
        self.stop();
    }

    /// Tears down the display link and quits. Used by the bring-up mode.
    fn stop(&self) {
        self.teardown_window_runtime();
        if let Some(mtm) = MainThreadMarker::new() {
            objc2_app_kit::NSApplication::sharedApplication(mtm).terminate(None);
        }
    }
}

pub(crate) fn configure_layer(layer: &CAMetalLayer, device: &ProtocolObject<dyn MTLDevice>) {
    layer.setDevice(Some(device));
    layer.setPixelFormat(DRAWABLE_FORMAT);
    layer.setFramebufferOnly(true);
    layer.setMaximumDrawableCount(3);
    layer.setDisplaySyncEnabled(true);
    layer.setPresentsWithTransaction(false);

    // Tag the layer sRGB explicitly, as the design requires. Without this the drawable is
    // interpreted in the display's native space, and on a machine with a P3 built-in
    // and a wider external panel the same buffer reads as two different colours.
    // Display P3 is out of scope for v1 precisely so this stays fixed.
    // SAFETY: `kCGColorSpaceSRGB` is an immutable CFString constant exported by
    // CoreGraphics; reading it is always valid.
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
    layer.setColorspace(srgb.as_deref());

    // A geometry change leaves the previous frame in the layer while the new drawable is
    // still being rendered, and the default `kCAGravityResize` fits that texture to the
    // new bounds. Measured over a `⌘D` recording, frame by frame: the surviving pane drew
    // its own previous full-width content at **x-scale 0.496** for 2, 3 and 1 frames over
    // three splits. The give-away that it is the old texture and not a frame drawn at the
    // wrong size is that the squeezed frame still carries the *unreflowed* line. Pinning
    // the contents crops that texture instead of scaling it, and costs nothing per frame.
    //
    // A/B'd with `MT_SPLIT_TEST=1` under a screen recording, measured by
    // `docs/handoff/2026-08-13-rendering-and-scroll/tools/xscale.py`: without this line the
    // split shows two frames at x-scale 0.496; with it, no frame drops below the floor and
    // the pane keeps its glyph width while the stale texture is cropped at the pane edge.
    //
    // Only the horizontal axis is covered, because `⌘D` changes width alone. Left is
    // certain either way — the text is left-aligned, so the crop happens on the far side
    // from the ink. The vertical corner is still a choice nothing here has measured.
    layer.setContentsGravity(unsafe { kCAGravityTopLeft });

    // CAMetalDisplayLink owns drawable acquisition and hands each update its drawable;
    // no independent `nextDrawable()` call may compete with it on the main thread.
}

fn is_window_visible(window: &NSWindow) -> bool {
    use objc2_app_kit::NSWindowOcclusionState;
    window
        .occlusionState()
        .contains(NSWindowOcclusionState::Visible)
}

/// The system's Reduce Motion setting.
///
/// Under it, morph and the cursor ease are dropped and the flash is kept: the flash
/// carries information about what changed, the others are motion for its own sake.
fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// An `NSEvent` as the overlay understands it (`mt-gpu` imports no AppKit).
///
/// Editing keys come from the key code, because that is the only thing that is the same
/// on every layout; a character comes from `characters`, not
/// `charactersIgnoringModifiers`, so a shifted letter arrives shifted.
pub(crate) fn overlay_key_of(event: &NSEvent) -> Option<mt_gpu::Key> {
    use mt_gpu::Key;
    let key = match event.keyCode() {
        keys::vk::UP => Key::Up,
        keys::vk::DOWN => Key::Down,
        keys::vk::LEFT => Key::Left,
        keys::vk::RIGHT => Key::Right,
        keys::vk::RETURN | keys::vk::KEYPAD_ENTER => Key::Enter,
        keys::vk::ESCAPE => Key::Escape,
        keys::vk::TAB => Key::Tab,
        keys::vk::DELETE => Key::Backspace,
        keys::vk::HOME => Key::Home,
        keys::vk::END => Key::End,
        _ => {
            let flags = event.modifierFlags();
            // A chord's *letter* still has to reach the panel — `⌘⇧R` is a settings
            // binding — so the character is read from the unmodified string when a
            // modifier is down and from the typed one otherwise.
            //
            // The fold is part of that: a chord is matched against a lower-case letter,
            // so `⌘⇧R` arrives as `r`. Typed text is *not* folded — folding it meant the
            // find field could never hold a capital, which is exactly what the `Aa`
            // switch exists to distinguish.
            if flags.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control) {
                let c = event
                    .charactersIgnoringModifiers()?
                    .to_string()
                    .chars()
                    .next()?;
                return Some(Key::Char(c.to_ascii_lowercase()));
            }
            let c = event.characters()?.to_string().chars().next()?;
            Key::Char(c)
        }
    };
    Some(key)
}

/// Modifier state as the overlay understands it.
///
/// Lifted out of `on_overlay_key` so the settings window reads a chord exactly the way the
/// palette does — two copies would be two chances for them to disagree about `⇥`.
pub(crate) fn overlay_mods_of(event: &NSEvent) -> mt_gpu::Mods {
    let flags = event.modifierFlags();
    mt_gpu::Mods {
        command: flags.contains(NSEventModifierFlags::Command),
        shift: flags.contains(NSEventModifierFlags::Shift),
        control: flags.contains(NSEventModifierFlags::Control),
        option: flags.contains(NSEventModifierFlags::Option),
    }
}

/// `CACurrentMediaTime()`, the same clock the display link timestamps use.
pub fn current_time() -> f64 {
    objc2_quartz_core::CACurrentMediaTime()
}

/// Time represented by one display-link tick.
///
/// The link keeps ticking while the renderer is idle, so consecutive timestamps retain
/// the real 8.33/16.67 ms cadence even when no frame was submitted. A long pause means
/// the link itself stalled; use its next-target interval then instead of teleporting an
/// animation by the whole gap.
pub(crate) fn display_frame_delta(previous: f64, now: f64, nominal: f64) -> f64 {
    const MAX_STEP: f64 = 0.048;
    let nominal = nominal.clamp(0.0, MAX_STEP);
    let observed = now - previous;
    if previous > 0.0 && observed.is_finite() && (0.0..=MAX_STEP).contains(&observed) {
        observed
    } else {
        nominal
    }
}

/// Which button an event names. AppKit reports it as a number; the protocol wants a
/// name, and anything past the third is not expressible in a report.
fn button_of(event: &NSEvent) -> Button {
    match event.buttonNumber() {
        1 => Button::Right,
        2 => Button::Middle,
        _ => Button::Left,
    }
}

/// Whether this modifier state means the link affordance is live.
///
/// ⌘ and nothing else asked about it: `mouseDown:`'s link branch tests exactly this, and
/// an affordance that lights under a chord the click then declines — or stays dark under
/// one it takes — is worse than no affordance at all. So `⌘⇧` arms it, because `⌘⇧`-click
/// opens the link.
fn link_hover_armed(flags: NSEventModifierFlags) -> bool {
    flags.contains(NSEventModifierFlags::Command)
}

/// Half-open on the far edges, the way `NSMouseInRect` is: two panes share a boundary, and
/// a point on it has to belong to exactly one of them.
fn rect_contains(rect: NSRect, point: NSPoint) -> bool {
    point.x >= rect.origin.x
        && point.y >= rect.origin.y
        && point.x < rect.origin.x + rect.size.width
        && point.y < rect.origin.y + rect.size.height
}

/// Whether the window should be posting `mouseMoved:`.
///
/// This is a per-motion cost on the main thread, so the answer has to be `false` the
/// instant nothing is listening — see `sync_mouse_moved_events` for what asks.
fn wants_mouse_moved(panel_open: bool, hover_armed: bool, terminal_motion: bool) -> bool {
    panel_open || hover_armed || terminal_motion
}

/// Whether refused input has earned a sound.
///
/// `send_input` says `false` for two different things. One is a write queue saturated by a
/// child that is not reading: something typed or pasted is genuinely lost, the hand has no
/// other way to learn it, and a beep is the right answer. The other is a session that has
/// already ended — and there the beep is wrong twice over. Nothing was lost that could have
/// arrived, and by design the pane of a dead session stays open precisely so it can
/// be scrolled and read, which people do while typing into it. Beeping on every keystroke
/// there turns a held key into a machine gun.
/// What a pane accepts from a drag.
///
/// Registration is a flag on the view, not a subscription. Until a drag session actually
/// enters this window nothing here is called, no timer runs and no extra event is asked
/// for — which is what makes this the opposite of `acceptsMouseMovedEvents`, and why that
/// one is gated four ways in [`TerminalView::sync_mouse_moved_events`] and this one is not
/// gated at all.
///
/// Images are on the list so that an image dragged out of a browser — which is pixels, not
/// a file — takes the same route a pasted screenshot does.
fn dragged_types() -> Retained<NSArray<NSPasteboardType>> {
    // SAFETY: AppKit initializes these process-wide constants.
    unsafe {
        NSArray::from_slice(&[
            NSPasteboardTypeFileURL,
            NSPasteboardTypeString,
            NSPasteboardTypePNG,
            NSPasteboardTypeTIFF,
        ])
    }
}

fn input_loss_is_audible(accepted: bool, child_exited: bool) -> bool {
    !accepted && !child_exited
}

/// Whether this pane draws the window's *live* caret, as opposed to a parked one.
///
/// A split draws one caret per pane, and two or three carets that all look active tell the
/// user nothing about where their typing goes. The pane without the keyboard should wear
/// `cursor_colour`'s parked `--d3` **and** stop blinking: colour alone is a palette-dependent
/// hint, while a blink is the strongest "type here" signal on the screen and has to belong
/// to exactly one pane.
///
/// A window with one pane always owns it, whatever the keyboard is doing. That window has
/// looked the way it looks since the first release and nothing here may change it — and an
/// unfocused *window* is the pacer's business (`pacer.set_key`), not this function's.
///
fn pane_owns_caret(is_key_pane: bool, pane_count: usize) -> bool {
    pane_count <= 1 || is_key_pane
}

fn modifiers_of(event: &NSEvent) -> MouseModifiers {
    let flags = event.modifierFlags();
    MouseModifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        alt: flags.contains(NSEventModifierFlags::Option),
        control: flags.contains(NSEventModifierFlags::Control),
    }
}

/// The text of an `NSString` or `NSAttributedString`, which is what an input method
/// may hand to `insertText:` or `setMarkedText:` — the protocol allows either.
fn text_of(object: &AnyObject) -> String {
    if let Some(string) = object.downcast_ref::<NSString>() {
        return string.to_string();
    }
    // An attributed string answers `string` with its plain text.
    let plain: Option<Retained<NSString>> = unsafe { msg_send![object, string] };
    plain.map(|s| s.to_string()).unwrap_or_default()
}

/// Hands a URL or a path to the system.
///
/// A path goes through `fileURLWithPath:`, never through a `file://` string.
/// `URLWithString:` parses an already-percent-encoded URL, so a directory with a space in
/// it — or any non-ASCII, which is most of the world — came back nil and the click did
/// nothing at all. `fileURLWithPath:` takes a path as a path and does the encoding.
///
/// `NSWorkspace` then opens it with the user's own default for that type, the same as a
/// double click in Finder would.
fn open_target(target: &str) {
    // A scheme, not a path: `link_target` only ever hands back one of the two, and the
    // schemes it recognises are `https`, `http`, `file`, `ftp` and `mailto`.
    let has_scheme = target.starts_with("mailto:")
        || target.split_once("://").is_some_and(|(scheme, rest)| {
            !scheme.is_empty() && !scheme.contains('/') && !rest.is_empty()
        });
    let string = NSString::from_str(target);
    let url = if has_scheme {
        objc2_foundation::NSURL::URLWithString(&string)
    } else {
        Some(objc2_foundation::NSURL::fileURLWithPath(&string))
    };
    let Some(url) = url else { return };
    objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
}

/// The two Apple layouts whose Option key historically acted as terminal Alt here.
/// Other identifiers — including custom layouts — use macOS text in `automatic` mode;
/// choosing `Esc+` remains the explicit, layout-independent terminal-Alt override.
fn is_us_input_source_id(identifier: &str) -> bool {
    matches!(identifier, "com.apple.keylayout.US" | "com.apple.keylayout.ABC")
}

fn effective_option_mode(
    setting: mt_core::settings::MacosOptionMode,
    us_layout: bool,
) -> EffectiveOptionMode {
    use mt_core::settings::MacosOptionMode;
    match setting {
        MacosOptionMode::Auto if us_layout => EffectiveOptionMode::LegacyUs,
        MacosOptionMode::Auto | MacosOptionMode::Native => EffectiveOptionMode::Native,
        MacosOptionMode::Esc => EffectiveOptionMode::Esc,
    }
}

/// The compatibility exception belongs only to automatic mode on the two standard US
/// sources. Explicit `Esc+` is unconditionally terminal Alt, like other terminals.
fn legacy_us_dead_key(flags: NSEventModifierFlags, key_code: u16) -> bool {
    const DEAD_KEY_LEAD_INS: [u16; 5] = [
        keys::vk::E,
        keys::vk::I,
        keys::vk::U,
        keys::vk::N,
        keys::vk::GRAVE,
    ];
    flags.contains(NSEventModifierFlags::Option)
        && !flags.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control)
        && DEAD_KEY_LEAD_INS.contains(&key_code)
}

/// Pure policy seam for the AppKit route. Once composition has started the input method
/// owns every key until it commits or cancels; otherwise terminal editing keys and real
/// Command/Control chords stay out of text interpretation.
fn text_input_owns_key(
    composing: bool,
    flags: NSEventModifierFlags,
    key_code: u16,
    option_mode: EffectiveOptionMode,
) -> bool {
    let option_is_terminal = flags.contains(NSEventModifierFlags::Option)
        && match option_mode {
            EffectiveOptionMode::Native => false,
            EffectiveOptionMode::LegacyUs => !legacy_us_dead_key(flags, key_code),
            EffectiveOptionMode::Esc => true,
        };
    composing
        || (!flags.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control)
            && !option_is_terminal
            && !keys::is_editing_key(key_code))
}

/// Resolves an asymmetric left/right policy. If synthetic input supplies Option without
/// a pressed side, prefer native text: inventing an Escape byte is the irreversible path.
fn option_side_policy(
    left_down: bool,
    right_down: bool,
    left_mode: EffectiveOptionMode,
    right_mode: EffectiveOptionMode,
) -> EffectiveOptionMode {
    match (left_down, right_down) {
        (true, true) => left_mode.max(right_mode),
        (true, false) => left_mode,
        (false, true) => right_mode,
        (false, false) => EffectiveOptionMode::Native,
    }
}

/// Keeps physical modifiers for application shortcuts while giving the encoder only the
/// Option semantics it should put on the wire.
fn terminal_modifiers(
    mut mods: Modifiers,
    option_mode: EffectiveOptionMode,
    key_code: u16,
) -> Modifiers {
    if mods.option {
        mods.option = option_mode != EffectiveOptionMode::Native
            || mods.control
            || mods.command
            || keys::is_editing_key(key_code);
    }
    mods
}

/// The origin a press leaves behind for a later drag to extend from.
fn selection_origin_at(point: [f64; 2], cell: Option<(u16, u16)>) -> Option<SelectionOrigin> {
    cell.map(|cell| SelectionOrigin { point, cell })
}

/// Where a release is reported: under the pointer, or — once the pointer has left the
/// grid — wherever the child last saw the button.
fn release_report_cell(
    current: Option<(u16, u16)>,
    owed: Option<(u16, u16)>,
) -> Option<(u16, u16)> {
    current.or(owed)
}

/// Slot for a button in `ReleaseOwed`. A match rather than `as usize`, so a new variant
/// is a compile error here instead of an out-of-range index at runtime.
const fn button_index(button: Button) -> usize {
    match button {
        Button::Left => 0,
        Button::Middle => 1,
        Button::Right => 2,
        Button::WheelUp => 3,
        Button::WheelDown => 4,
    }
}

/// The cell a reported press happened in, held until its release is reported.
///
/// A press the child accepted owes it a release. The pointer can leave the grid before
/// the button comes up — over the titlebar band, or off the window entirely — and then
/// there is no cell under it to report, so the release was dropped and the child went on
/// believing the button was down. The remembered cell is what the release falls back to.
///
/// Fixed size, no allocation: five slots of `Option<(u16, u16)>`, touched twice a click.
#[derive(Default)]
struct ReleaseOwed([Option<(u16, u16)>; 5]);

impl ReleaseOwed {
    fn mark_pressed(&mut self, button: Button, cell: (u16, u16)) {
        self.0[button_index(button)] = Some(cell);
    }

    /// Keeps the fallback coordinate current while the button is down. Deliberately does
    /// not create a debt: tracking switched on mid-gesture would otherwise owe a release
    /// for a press the child never saw.
    fn note_drag(&mut self, button: Button, cell: (u16, u16)) {
        let slot = &mut self.0[button_index(button)];
        if slot.is_some() {
            *slot = Some(cell);
        }
    }

    /// Clears the debt as it hands it over, so one press can force at most one release.
    fn take_owed(&mut self, button: Button) -> Option<(u16, u16)> {
        self.0[button_index(button)].take()
    }
}

/// Grid lines per second a held selection drag scrolls at, `overshoot` points past the
/// edge of the grid.
///
/// Signed to match [`Renderer::scroll_drag`]: positive walks back through history, which
/// is where a drag above the first row is heading, and negative walks forward. Zero
/// inside the grid, and that zero is what stops the pump.
///
/// It accelerates, because a fixed rate has to choose between unusable for a long
/// selection and impossible to stop one line short. The ramp is squared rather than
/// linear so that most of the pointer's travel buys the slow end, where the user is
/// placing the edge of the selection: half way out is a quarter of the speed.
///
/// Split out of `on_frame` for the reason `split_placement` is split out of the AppKit
/// call — the curve is the whole of the feel, and it is testable and an `NSEvent` is not.
fn autoscroll_lines_per_second(overshoot: f64) -> f64 {
    if overshoot == 0.0 {
        return 0.0;
    }
    let ramp = (overshoot.abs() / AUTOSCROLL_FULL_TILT_POINTS).min(1.0);
    let rate = AUTOSCROLL_MIN_LINES + (AUTOSCROLL_MAX_LINES - AUTOSCROLL_MIN_LINES) * ramp * ramp;
    if overshoot < 0.0 { rate } else { -rate }
}

fn selection_drag_started(origin: [f64; 2], current: [f64; 2]) -> bool {
    let dx = current[0] - origin[0];
    let dy = current[1] - origin[1];
    dx * dx + dy * dy >= SELECTION_DRAG_THRESHOLD_POINTS * SELECTION_DRAG_THRESHOLD_POINTS
}

fn titlebar_contains_y(view_height: f64, y: f64) -> bool {
    y >= (view_height - TITLEBAR_POINTS).max(0.0) && y <= view_height
}

/// Where the split view `split_terminal` builds has to go.
///
/// Split out of the AppKit call because that call cannot be tested: an `NSView` needs a
/// `MainThreadMarker` and the test harness runs on worker threads. The decision is the
/// whole of the bug — the old code took the first arm unconditionally, so a second
/// `⌘⇧D` replaced the window's contents with a split containing only the focused pane
/// and dropped whatever else was in the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitPlacement {
    /// The pane is the window's whole content: the split becomes the new content view.
    ContentView,
    /// The pane is the `index`-th subview of a split: the new split takes that slot and
    /// the panes on either side of it stay where they are.
    InParentSplit { index: usize },
    /// The pane hangs off something this code does not model.
    Unknown,
}

/// Which side of the pane being split the new terminal takes.
///
/// Only one axis exists — `PaneSplitView` is vertical-only — so this is left and right and
/// nothing else. Split Down and Split Up are deliberately absent rather than mapped onto
/// this: an item that silently made a side-by-side split would be worse than no item, and
/// the moment a horizontal axis lands they are an axis argument beside this one, not a
/// second pair of variants here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitSide {
    /// `⌘D` and Split Right: the new pane takes the space on the right.
    Right,
    /// Split Left: the new pane goes in *before* the pane being split, so the existing
    /// one moves right. No chord — Ghostty and Warp give it none either.
    Left,
}

/// Which of the new split's two slots the new pane takes.
///
/// The whole of the left/right difference, and split out for the reason
/// [`split_placement`] is: the two `addSubview` calls it decides between cannot be run
/// without a window, and getting them the wrong way round is invisible in a screenshot of
/// two identical panes.
fn new_pane_slot(side: SplitSide) -> usize {
    match side {
        SplitSide::Right => 1,
        SplitSide::Left => 0,
    }
}

/// The pane being split and the newcomer, in the order they will sit in. `addSubview:`
/// appends, so this *is* left to right — and it is driven by `new_pane_slot` rather than by
/// a second match, so the tested decision is the one the window gets.
fn in_order<'a>(side: SplitSide, pane: &'a NSView, second: &'a NSView) -> [&'a NSView; 2] {
    if new_pane_slot(side) == 0 {
        [second, pane]
    } else {
        [pane, second]
    }
}

/// Being the content view is asked first on purpose. A content view *does* have a
/// superview — the window's private frame view — and that view is not an `NSSplitView`, so
/// a parent-first order would send the very first `⌘⇧D` down the `Unknown` arm and refuse
/// to split at all. A laxer test that only asked whether a superview exists would be worse
/// still: it would reparent a view `NSWindow` believes it owns.
fn split_placement(is_content_view: bool, index_in_split_parent: Option<usize>) -> SplitPlacement {
    match (is_content_view, index_in_split_parent) {
        (true, _) => SplitPlacement::ContentView,
        (false, Some(index)) => SplitPlacement::InParentSplit { index },
        (false, None) => SplitPlacement::Unknown,
    }
}

/// What closing a pane does to the tree — the inverse of [`SplitPlacement`].
///
/// Split out of the AppKit calls for the same reason: the surgery cannot be tested, and
/// the way to get it wrong is silent. Removing one of a split's two children leaves a
/// split with a single child and a divider with nothing on the far side of it, so the
/// survivor has to be lifted into the *grandparent* — which is exactly the step
/// `split_terminal` performs in reverse when it nests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneRemoval {
    /// The pane is the window's whole content. There is nothing to close but the window.
    LastPane,
    /// The parent split keeps more than one child once this pane goes: only the pane is
    /// removed, and the split lays out what is left.
    RemoveFromSplit,
    /// The parent split is left holding one child and is itself the window's content
    /// view: the survivor becomes the content view.
    CollapseIntoContentView,
    /// The same, one level in: the survivor takes the parent split's slot in the
    /// grandparent, so the panes on either side of it stay where they are.
    CollapseIntoGrandparent { index: usize },
    /// The pane hangs off something this code does not model.
    Unknown,
}

/// `siblings` counts the parent split's subviews, this pane included.
///
/// Being the content view is asked first for `split_placement`'s reason — a content view's
/// superview is the window's private frame view, not a split. `Unknown` is the answer for
/// every shape this code did not build, and `close_pane` refuses to act on it: `⌘W` doing
/// nothing is recoverable, and a window closed with three live children in it is not.
fn pane_removal(
    is_content_view: bool,
    siblings: Option<usize>,
    parent_is_content_view: bool,
    parent_index_in_grandparent: Option<usize>,
) -> PaneRemoval {
    match (is_content_view, siblings) {
        (true, _) => PaneRemoval::LastPane,
        (false, Some(count)) if count > 2 => PaneRemoval::RemoveFromSplit,
        (false, Some(2)) => match (parent_is_content_view, parent_index_in_grandparent) {
            (true, _) => PaneRemoval::CollapseIntoContentView,
            (false, Some(index)) => PaneRemoval::CollapseIntoGrandparent { index },
            (false, None) => PaneRemoval::Unknown,
        },
        // No parent split, or a split holding only this pane: nothing builds either shape,
        // and removing the pane would leave an empty split as somebody's only child.
        (false, _) => PaneRemoval::Unknown,
    }
}

/// What a pane does about its child having gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExitDisposition {
    /// Not yet: either the child is still there, or it is gone and `waitpid` has not said
    /// how. The two are one answer here because both mean "do not act".
    Wait,
    /// However it ended, the terminal goes with it.
    Close,
    /// The shell never started. The pane stays, with the dead-session footer and
    /// whatever the shell managed to print before it died — which is the message.
    ///
    /// Unlike `Wait` this is final: asking again on the next pump gives the same answer.
    Keep,
    /// The child ended the way it was meant to, and `window.close_on_exit` is off.
    ///
    /// A separate answer from `Keep` rather than the same one, because `Keep` carries a
    /// diagnosis — "the shell exited before its first prompt" — and printing that about a
    /// shell the user dismissed at a prompt would be a lie the setting caused (`R9e-03`).
    /// Nothing is printed here: the dead-session footer is already on screen with
    /// the shell's name and its exit code, which is the explanation this case needs.
    ///
    /// Not latched, unlike `Keep`: the answer depends on a setting rather than on an age,
    /// so a user who turns the row back on while a spent pane is up gets it closed on the
    /// next pump, which is what they just asked for.
    Stay,
}

/// How long after the spawn a child that never reported a prompt is still judged to have
/// died *starting*, rather than to have been dismissed.
///
/// Measured on this machine, through the real spawn path (`$SHELL` = `/bin/zsh`, the
/// `ZDOTDIR` wrapper and the integration it injects): the first OSC 133 `B` lands at 202 ms
/// cold and 156–163 ms warm over six runs, median 158 ms. Three seconds is ~15× the cold
/// measurement, and the error is deliberately asymmetric: too short leaves the bug in place
/// for a slow broken rc, while too long only means a shell with no integration that was
/// dismissed inside three seconds keeps a footer the user closes with ⌘W.
const STARTUP_GRACE_SECONDS: f64 = 3.0;

/// The owner's call, after using Ghostty and Warp: the terminal closes when its child does
/// and focus lands on a neighbour, instead of a window sitting there with a footer in it.
///
/// **Any** end counts — `exit`, a non-zero exit, and death by a signal alike. A signalled
/// child keeping its window was offered as a deviation and turned down ("да, делаем как
/// Ghostty"), so `Exited` and `Signalled` share this arm deliberately: the two are one
/// answer, not an arm nobody got round to writing.
///
/// `None` is the state the child is in for a pump or two on the way out — `child_exited`
/// latches on the reader's EOF before `waitpid` answers — and it is also what a session
/// that never had a child looks like, which is why it cannot close. Waiting for the status
/// costs that pump and buys a close only ever taken on a child known to be gone. One that
/// never lands at all (`ECHILD`, someone else reaped) leaves the dead-session footer
/// up, which is what this app did before this task.
///
/// # The shell that never started (W2-29 Part B)
///
/// Closing on *any* end opens one hole: a shell that execs fine and then dies — a broken
/// `~/.zshrc`, a `zsh` that refuses its own config — takes its window down within a pump or
/// two, so there is nothing left to read and nothing to report. `exec` failing is Part A's,
/// and is already reported with its errno before a window opens; this is the other case.
///
/// The key is the session never having *got started*, not a clock on its own: a user typing
/// `exit` at a prompt must always close the pane, which is the whole of what W2-24 built.
/// `reached_prompt` is that signal — this build injects shell integration through the
/// startup files it hands the shell (`ZDOTDIR` for zsh, `ENV` for bash, fish's own), so
/// OSC 133's prompt marker is there for the default shell, and a session that reported one
/// was a working terminal. The age is the fallback for a shell that reports nothing at
/// all.
/// # The setting (`R9e-03`)
///
/// `close_on_exit` is applied **after** the four-way reading above, not woven into it, and
/// the order is the point: a shell that never started is kept whatever the setting says,
/// because that case is a diagnosis rather than a policy. The setting only ever turns a
/// `Close` into a `Stay`.
fn exit_disposition(
    status: Option<mt_core::ChildExit>,
    reached_prompt: bool,
    age_since_spawn: Option<f64>,
    close_on_exit: bool,
) -> ExitDisposition {
    let ended = match (status, reached_prompt, age_since_spawn) {
        (None, _, _) => ExitDisposition::Wait,
        // It reached a prompt, so it was a terminal. However it ended, it ended on purpose.
        (Some(_), true, _) => ExitDisposition::Close,
        (Some(_), false, Some(age)) if age < STARTUP_GRACE_SECONDS => ExitDisposition::Keep,
        // No session to have an age, so nothing says it died starting: W2-24's answer.
        (Some(_), false, _) => ExitDisposition::Close,
    };
    match ended {
        ExitDisposition::Close if !close_on_exit => ExitDisposition::Stay,
        other => other,
    }
}

/// What a ring does, once the row's mode and the window's state are both known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BellAction {
    /// `NSBeep()`.
    Beep,
    /// The Dock asks for attention.
    Attention,
}

/// The bell's policy, with no AppKit in it.
///
/// `Attention` is the only mode that reads the window, and the read is the whole mode: a
/// Dock icon bouncing for a window the user is already typing into is noise, and the case
/// the mode exists for is the long build finishing in a tab nobody is looking at. `audible`
/// deliberately does **not** ask — a terminal bell that goes quiet when you are looking at
/// it is not a bell (`R9e-05`).
///
/// `Visual` has **no** AppKit act, and that is the mode rather than an omission: the flash
/// is a quad the renderer pushes into its own chrome layer when it latches the ring
/// (`R9h-01`). Returning `None` here is what keeps it silent — a `visual` bell that also
/// beeped would be two bells.
fn bell_action(mode: mt_core::settings::BellMode, window_is_key: bool) -> Option<BellAction> {
    use mt_core::settings::BellMode;
    match mode {
        BellMode::Off | BellMode::Visual => None,
        BellMode::Audible => Some(BellAction::Beep),
        BellMode::Attention => (!window_is_key).then_some(BellAction::Attention),
    }
}

/// Whether `window.opacity` leaves the window opaque.
///
/// A free function with the comparison written out once: `isOpaque` is asked by AppKit,
/// the window's own flag is set from the same answer, and the layer's from that — three
/// callers that must never disagree, which a `>=` repeated three times eventually would.
/// Anything at or above 1.0 is opaque, which is the shipped value and the path this build
/// took before the row existed (`R9e-06`).
fn window_is_opaque(opacity: f64) -> bool {
    opacity >= 1.0
}

/// Which pane takes the keyboard when the one at `closing` goes, as an index into the
/// window's pane list *before* the removal.
///
/// The pane to the right, so a run of `⌘W` walks along the window instead of jumping back
/// to the start; the one to the left when the closing pane is the last, because there is
/// no right. Something has to be chosen: a window whose first responder has just been
/// removed makes the window itself first responder, and a window swallows keystrokes.
fn pane_to_focus_after_close(count: usize, closing: usize) -> Option<usize> {
    if count < 2 || closing >= count {
        return None;
    }
    Some(if closing + 1 < count {
        closing + 1
    } else {
        closing - 1
    })
}

/// The pane `⌘]` (`delta` 1) or `⌘[` (`delta` -1) moves to, wrapping at either end.
fn neighbour_pane(count: usize, index: usize, delta: isize) -> Option<usize> {
    if count < 2 || index >= count {
        return None;
    }
    let wrapped = (index as isize + delta).rem_euclid(count as isize);
    Some(wrapped as usize)
}

/// The direction a `⌘⌥` arrow moves the keyboard, on screen rather than in a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

/// `⌘⌥` and an arrow, and nothing else.
///
/// Option alone is Meta — `⌥←`/`⌥→` send `ESC b`/`ESC f`, which is readline's word motion
/// and every shell's — and bare `⌘←`/`⌘→` are macOS's beginning- and end-of-line. iTerm2
/// and Ghostty both put pane focus on `⌘⌥` for exactly that reason.
/// Whether this chord acts on **one pane** — and so may only be claimed by the pane that
/// holds the keyboard.
///
/// `performKeyEquivalent:` walks the subview tree and stops at the first view that answers
/// yes. In a split that is the leftmost pane, never the focused one, so a chord claimed
/// here without a focus check runs against the wrong terminal: `⌘←` moved the caret in the
/// other shell, `⌘C` copied the other pane's selection, `⌘⇧D` split the other pane.
/// Declining lets the walk carry on; if no pane claims it, AppKit still delivers it to the
/// first responder as an ordinary `keyDown:`.
///
/// A free function because the gate is the whole bug: an `NSView` needs a
/// `MainThreadMarker` and the harness runs on worker threads, so left inside the ObjC
/// method this could never be tested, and the next chord added would forget the check the
/// same way this one did.
fn claims_pane_chord(
    key_code: u16,
    mods: Modifiers,
    chars: &str,
    plain_command: bool,
    overlay_has_focus: bool,
) -> bool {
    if keys::is_command_editing_shortcut(key_code, mods) {
        return true;
    }
    if !plain_command {
        return false;
    }
    if matches!(
        key_code,
        keys::vk::UP | keys::vk::DOWN | keys::vk::RETURN
    ) {
        return true;
    }
    // Unshifted only. `⌘⇧F` was claimed here too and then matched nothing in `on_key`, so
    // it fell through to the legacy search field — a second input surface reachable by a
    // chord nothing documented.
    !mods.shift && chars.eq_ignore_ascii_case("f")
        || chars.eq_ignore_ascii_case("c")
        || chars.eq_ignore_ascii_case("v")
        // No `⌘T`: this claim is what returns `handled` to AppKit, so keeping it after
        // `on_key`'s arm went would swallow the chord and leave the menu's New Tab
        // unreachable. `⌘K` is claimed for the opposite reason — without it AppKit hands
        // it to the menu bar and `keyDown:` never sees it. `⌘,` used to be claimed here
        // too, back when Settings had an arm in `on_key`; it does not any more (the menu
        // item owns the chord), and the claim outlived it — silently eating the keystroke
        // on every layout where the physical comma key's unshifted character is actually
        // `","`, which was most of them.
        || chars.eq_ignore_ascii_case("k")
        // The three font-size chords. Claimed as of `R9f-01`, and the claim is what keeps
        // the View menu's new items *badges*: AppKit offers a key equivalent to the view
        // tree before the menu, so the focused pane still runs `font_size_chord` and the
        // item only ever fires from a click. Without this the menu would quietly become
        // the live path for a chord that has worked from `keyDown:` all along.
        || !mods.shift && matches!(chars, "=" | "-" | "0")
        // `⌘+` is `"="` with shift held — `charactersIgnoringModifiers` reports the base
        // character — so the shifted form has to be claimed too or `⌘+` alone falls
        // through to the menu.
        || mods.shift && chars == "="
        // `⌘⇧R` resets the visible settings section, and only means anything while that
        // screen is up.
        || mods.shift && chars.eq_ignore_ascii_case("r") && overlay_has_focus
        || mods.shift
            && (chars.eq_ignore_ascii_case("p")
                || chars.eq_ignore_ascii_case("d")
                || chars == "["
                || chars == "]")
        || !mods.shift && (chars == "[" || chars == "]")
        || !mods.shift && chars.eq_ignore_ascii_case("d")
}

fn focus_direction(key_code: u16, mods: Modifiers) -> Option<FocusDirection> {
    if !mods.command || !mods.option || mods.control || mods.shift {
        return None;
    }
    match key_code {
        keys::vk::LEFT => Some(FocusDirection::Left),
        keys::vk::RIGHT => Some(FocusDirection::Right),
        keys::vk::UP => Some(FocusDirection::Up),
        keys::vk::DOWN => Some(FocusDirection::Down),
        _ => None,
    }
}

/// What a font-size chord asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontSizeChord {
    Grow,
    Shrink,
    Reset,
}

/// `⌘=`/`⌘+`, `⌘-` and `⌘0` — grow, shrink and reset the grid font, the way every browser
/// and terminal binds them.
///
/// Shift is not checked: `charactersIgnoringModifiers` reports the same base character
/// whether or not it is held (`⌘]`/`⌘⇧]` above read the same way), so `⌘+` arrives as
/// plain `"="` with `mods.shift` set, and excluding shift here would just make the chord
/// everyone types by habit fail silently.
fn font_size_chord(chars: &str, mods: Modifiers) -> Option<FontSizeChord> {
    if !mods.command || mods.control || mods.option {
        return None;
    }
    match chars {
        "=" => Some(FontSizeChord::Grow),
        "-" => Some(FontSizeChord::Shrink),
        "0" => Some(FontSizeChord::Reset),
        _ => None,
    }
}

/// `⌘⇧↩` — Warp's Toggle Maximize Active Pane, and nothing else.
///
/// Shift is what tells it from `⌘⏎`, which folds the focused command and takes no notice of
/// shift at all: without this the two chords were one, and the shifted form folded.
fn is_maximize_chord(key_code: u16, mods: Modifiers) -> bool {
    mods.command && mods.shift && !mods.control && !mods.option && key_code == keys::vk::RETURN
}

/// `⌃⇥` (1) and `⌃⇧⇥` (-1), Warp's chords for the next and previous tab. They sit beside
/// `⌘⇧]`/`⌘⇧[`, which stay: those are the macOS convention and this app committed to them.
///
/// The trade, stated rather than stumbled into: a terminal that claims `⌃⇥` can never hand
/// Ctrl-Tab to a full-screen program. What that costs, exactly: `⌃⇥` reached the child as a
/// bare `\t` (`encode_with_cursor_mode`'s unshifted `vk::TAB` arm), which no program could
/// tell from Tab anyway; `⌃⇧⇥` reached it as `CSI 1 ; mod Z`, which one could. Warp claims
/// both, and so does this — but the second one is a real key taken away.
fn tab_step(key_code: u16, mods: Modifiers) -> Option<isize> {
    if key_code != keys::vk::TAB || !mods.control || mods.command || mods.option {
        return None;
    }
    Some(if mods.shift { -1 } else { 1 })
}

/// Which tab `⌘1`…`⌘9` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabTarget {
    /// Zero-based, so `⌘1` is `Index(0)`.
    Index(usize),
    /// `⌘9`, whatever the count — Ghostty's `last_tab`, and Safari's, and Finder's.
    Last,
}

/// `⌘1`…`⌘8` go to that tab and `⌘9` goes to the last one, however many there are.
///
/// Ghostty binds all nine and so does every macOS application that has tabs; this one
/// bound none of them, which was the largest single family missing from the set
/// (`R9f-01`). Nothing is taken from the child by claiming them: `encode_with_modes`
/// returns `None` for any Command combination outside the four editing keys, so `⌘4`
/// reached the shell as nothing at all before this.
///
/// Read from `charactersIgnoringModifiers` rather than the key code, so the number row and
/// the numeric keypad both work and no layout has to be enumerated. Any other modifier
/// makes it a different chord — `⇧⌘1` is not this, and `⌥⌘1` is not either.
fn goto_tab(chars: &str, mods: Modifiers) -> Option<TabTarget> {
    if !mods.command || mods.control || mods.option || mods.shift {
        return None;
    }
    let mut digits = chars.chars();
    let (Some(digit), None) = (digits.next(), digits.next()) else {
        return None;
    };
    match digit {
        '9' => Some(TabTarget::Last),
        // `⌘0` is the font-size reset and is checked well before this; it is excluded
        // here too so the two can never depend on the order they are tested in.
        '1'..='8' => Some(TabTarget::Index(digit as usize - '1' as usize)),
        _ => None,
    }
}

/// A pane's rectangle as `[x, y, width, height]` in the window's own coordinate space,
/// which is y-up. A pane's `frame` is in its parent split's space and nested splits do not
/// share one, so the caller converts before asking.
type PaneRect = [f64; 4];

/// Half a point: below the width of the thinnest divider AppKit draws, and above the
/// rounding `adjustSubviews` leaves in a frame. Without it two panes whose edges differ by
/// a fraction of a point read as "one is nearer" and the overlap rule below never runs.
const PANE_EDGE_TOLERANCE_POINTS: f64 = 0.5;

/// How far `cand` sits past the focused pane's edge in `direction`, and how much of the
/// perpendicular axis the two share. A negative gap means it is not on that side at all.
fn gap_and_overlap(from: &PaneRect, cand: &PaneRect, direction: FocusDirection) -> (f64, f64) {
    let (fx0, fy0, fx1, fy1) = (from[0], from[1], from[0] + from[2], from[1] + from[3]);
    let (cx0, cy0, cx1, cy1) = (cand[0], cand[1], cand[0] + cand[2], cand[1] + cand[3]);
    let (gap, from_low, from_high, cand_low, cand_high) = match direction {
        FocusDirection::Left => (fx0 - cx1, fy0, fy1, cy0, cy1),
        FocusDirection::Right => (cx0 - fx1, fy0, fy1, cy0, cy1),
        // Window coordinates are y-up, so what is above has the larger y.
        FocusDirection::Up => (cy0 - fy1, fx0, fx1, cx0, cx1),
        FocusDirection::Down => (fy0 - cy1, fx0, fx1, cx0, cx1),
    };
    (
        gap,
        (from_high.min(cand_high) - from_low.max(cand_low)).max(0.0),
    )
}

/// The pane a `⌘⌥` arrow moves the keyboard to, as an index into `rects`.
///
/// `⌘[`/`⌘]` can walk the pane list because a list has a next element. An arrow cannot:
/// "the pane to the left" is a question about rectangles, and under nested splits the
/// answer is not the neighbouring index. Pure over frames so it is testable without a
/// view, the way `split_placement` and `pane_removal` are.
///
/// Nearest edge first, and a tie goes to the pane sharing most of the perpendicular axis —
/// so a wide pane below two narrow ones goes up to the one the caret is actually beside.
/// No wrap-around: an arrow at the edge does nothing, which is what every tiling terminal
/// does and what `⌘[`/`⌘]` already covers for cycling.
fn pane_in_direction(
    rects: &[PaneRect],
    focused: usize,
    direction: FocusDirection,
) -> Option<usize> {
    let from = rects.get(focused)?;
    let mut best: Option<(usize, f64, f64)> = None;
    for (index, cand) in rects.iter().enumerate() {
        // Explicit rather than left to the side test below: a pane caught mid-layout can
        // carry a zero or duplicated frame, and that must be a no-op, not a jump.
        if index == focused {
            continue;
        }
        let (gap, overlap) = gap_and_overlap(from, cand, direction);
        if gap < -PANE_EDGE_TOLERANCE_POINTS {
            continue;
        }
        // Panes meeting only at a corner are not neighbours in either direction.
        if overlap <= 0.0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, best_gap, best_overlap)) => {
                if (gap - best_gap).abs() > PANE_EDGE_TOLERANCE_POINTS {
                    gap < best_gap
                } else {
                    overlap > best_overlap
                }
            }
        };
        if better {
            best = Some((index, gap, overlap));
        }
    }
    best.map(|(index, _, _)| index)
}

/// Every terminal under `view`, depth first.
///
/// A pane never contains a pane, so the walk stops at one. Depth-first order *is*
/// left-to-right order here: splits are vertical-only, and a vertical `NSSplitView` lays
/// its subviews out in that direction. A horizontal split would break that correspondence,
/// and this is the function that would have to answer for it.
fn collect_panes(view: &NSView, out: &mut Vec<Retained<TerminalView>>) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        out.push(pane.retain());
        return;
    }
    for sub in view.subviews().iter() {
        collect_panes(&sub, out);
    }
}

/// This terminal's own scrollback chords: paging and jumping to an edge.
///
/// Plain PageUp/PageDown/Home/End are not here — `named_key_sequence` already sends
/// them to the child untouched, which is how `less`, `vim` and `htop` page themselves.
/// Shift is the near-universal convention other terminals use to claim paging for their
/// own history instead (xterm, GNOME Terminal, Konsole); ⌘Home/⌘End is this Mac's own
/// pairing for jumping to an edge, and free to take — outside the four
/// `is_command_editing_shortcut` keys, `encode_with_cursor_mode` sends no bytes at all
/// for a Command combo, so today ⌘Home and ⌘End already reach the child as nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollHistoryKey {
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// Recognises the four chords above from the same `key_code`/`Modifiers` pair `on_key`
/// already computes. Control or Option turns the chord into something else — Control
/// belongs to a program's own bindings and Option is Meta — and Shift with Command
/// together is neither of the two chords cleanly, so both are left alone rather than
/// guessed at.
fn scroll_history_key(key_code: u16, mods: Modifiers) -> Option<ScrollHistoryKey> {
    if mods.control || mods.option {
        return None;
    }
    // Exactly one of the two, never both: `⇧⇞` is the convention xterm, GNOME Terminal
    // and Konsole use, `⌘⇞` is the one Ghostty binds (`scroll_page_up`), and a user
    // arriving from either should not have to find out which this app chose. `⇧⌘⇞` stays
    // unclaimed — it is neither chord cleanly, and guessing is how a chord ends up doing
    // something nobody asked for.
    match key_code {
        keys::vk::PAGE_UP if mods.shift != mods.command => Some(ScrollHistoryKey::PageUp),
        keys::vk::PAGE_DOWN if mods.shift != mods.command => Some(ScrollHistoryKey::PageDown),
        keys::vk::HOME if mods.command && !mods.shift => Some(ScrollHistoryKey::Top),
        keys::vk::END if mods.command && !mods.shift => Some(ScrollHistoryKey::Bottom),
        _ => None,
    }
}

/// Lines a keyboard page (`⇧⇞` / `⇧⇟`) moves the viewport.
///
/// One row short of the grid's height, not the full height: paging by the whole grid
/// would put the last line the previous page showed at the very top of the next one —
/// gone from where the eye was and not yet found again. Keeping one line in common
/// between the two pages is what every terminal that pages does. `max(1)` only matters
/// for a one-row grid, which nothing in this app produces but a test can still
/// construct.
fn scroll_page_lines(grid_rows: u16) -> f64 {
    f64::from(grid_rows.saturating_sub(1).max(1))
}

/// The name a window falls back to when nothing else has one.
///
/// The product's name, capitalised, not the cargo binary's. `CFBundleName`,
/// `CFBundleDisplayName`, About Metalterm and Quit Metalterm all say `Metalterm`, and a
/// title bar spelling it differently reads as a different program — which is exactly what a
/// user sees first, before any shell has set a title of its own.
pub(crate) const DEFAULT_TITLE: &str = "Metalterm";

/// `$HOME`, read once.
///
/// `sync_window_title` runs 20 times a second per pane, and asking the environment on each
/// of those for something that cannot change within a process is waste with a lock in it.
fn home_dir() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| std::env::var("HOME").ok()).as_deref()
}

/// What a tab calls the directory the shell is in.
///
/// The folder's *name*, not its path: a tab in a group of four is about 200 pt wide, and a
/// path spends all of it on the leading part every tab shares — `~/Doc…/metal-terminal` says
/// less than `metal-terminal` in the same space. Home is `~` for the same reason a shell
/// prompt writes it that way.
///
/// Borrowed from `cwd`, so this costs nothing per pump; `"~"` and `"/"` are literals, which
/// outlive any `cwd`.
fn folder_label<'a>(cwd: &'a str, home: Option<&str>) -> Option<&'a str> {
    let trimmed = cwd.trim_end_matches('/');
    if trimmed.is_empty() {
        // `/` trims away to nothing, and the root is a directory like any other.
        return cwd.starts_with('/').then_some("/");
    }
    if home.is_some_and(|home| home.trim_end_matches('/') == trimmed) {
        return Some("~");
    }
    trimmed.rsplit('/').next().filter(|name| !name.is_empty())
}

/// The title a window wears, in the order the design gives it: what the program
/// set, then the foreground process's name, then — before the app's own name — the folder
/// the shell is in.
///
/// The folder tier is what a user actually sees, because the shipped integrations emit
/// OSC 7 on every prompt and OSC 0/2 never: a plain shell reaches this tier, and a program
/// that names itself (`vim README.md`) still wins, which is the point of leaving it fourth.
///
/// Trimmed before it is judged, and whitespace counts as nothing: a program *clears* its
/// title by sending an empty or blank OSC 0/2, and honouring that literally would leave the
/// tab strip showing a blank label rather than falling through to a name.
fn window_title<'a>(
    osc: Option<&'a str>,
    foreground: Option<&'a str>,
    folder: Option<&'a str>,
) -> &'a str {
    let named = |s: Option<&'a str>| s.map(str::trim).filter(|t| !t.is_empty());
    named(osc)
        .or_else(|| named(foreground))
        .or_else(|| named(folder))
        .unwrap_or(DEFAULT_TITLE)
}

/// What a pane does about the window's title on one pump.
///
/// Split out of the AppKit call because that call cannot be tested — an `NSWindow` needs a
/// `MainThreadMarker` and the harness runs on worker threads — and because `Unchanged` is
/// the whole performance argument: `setTitle:` is an ObjC message that can lay out a tab
/// bar, and it must not run on a pump that has nothing new to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleUpdate<'a> {
    /// Another pane holds the keyboard, so the window's title is not this pane's to keep
    /// track of. Forgetting it is what makes taking focus back set the title again.
    Forget,
    /// Already what this pane last set. No AppKit call, no allocation.
    Unchanged,
    /// Hand this to `setTitle:`.
    Set(&'a str),
}

/// `last_set` is what this pane put on the window, not what the window currently reads:
/// only the focused pane writes, so those agree for as long as focus does not move, and
/// `Forget` is how they are made to agree again when it does.
fn title_update<'a>(
    key_pane: bool,
    osc: Option<&'a str>,
    foreground: Option<&'a str>,
    folder: Option<&'a str>,
    last_set: Option<&str>,
) -> TitleUpdate<'a> {
    if !key_pane {
        return TitleUpdate::Forget;
    }
    let wanted = window_title(osc, foreground, folder);
    if last_set == Some(wanted) {
        TitleUpdate::Unchanged
    } else {
        TitleUpdate::Set(wanted)
    }
}

/// Where divider `index` goes so that `panes` panes come out equal.
///
/// A divider's position is the near edge of the gap, so it clears `index` whole panes and
/// the `index` dividers already behind it. Split out from the AppKit call because this is
/// the part with an off-by-one in it, and a window is a poor place to find one.
fn divider_position(total: f64, panes: usize, thickness: f64, index: usize) -> f64 {
    let gaps = panes.saturating_sub(1) as f64;
    let pane = (total - gaps * thickness) / panes.max(1) as f64;
    (index + 1) as f64 * pane + index as f64 * thickness
}

/// One split's dividers as a maximize found them.
struct SavedSplit {
    /// The split itself, so the restore puts these back on the view they came off rather
    /// than on whatever a second walk finds in that position.
    split: Retained<NSSplitView>,
    /// Absolute positions along the split's axis, one per divider.
    positions: Vec<f64>,
    /// The split's own length when they were taken, so a window resized in the meantime
    /// restores the same *proportions* rather than the same points.
    total: f64,
}

/// A split's length along its own axis.
fn split_length(split: &NSSplitView) -> f64 {
    let bounds = split.bounds();
    if split.isVertical() {
        bounds.size.width
    } else {
        bounds.size.height
    }
}

/// Where each divider sits now: the trailing edge of the pane before it. The split is
/// flipped, so this counts from the origin on both axes.
fn divider_positions(split: &NSSplitView) -> Vec<f64> {
    let vertical = split.isVertical();
    let subviews = split.subviews();
    subviews
        .iter()
        .take(subviews.len().saturating_sub(1))
        .map(|sub| {
            let frame = sub.frame();
            if vertical {
                frame.origin.x + frame.size.width
            } else {
                frame.origin.y + frame.size.height
            }
        })
        .collect()
}

/// Where divider `index` goes so that pane `target` has the split's whole length and every
/// other pane is nothing at all.
///
/// The dividers stack against the ends: the ones before the target sit on the dividers
/// already behind them, the ones after it sit against the far edge, less the dividers still
/// to come. A collapsed pane keeps its session and its child — `resize_drawable` bails out
/// below one pixel, so it is never even told it shrank.
fn maximized_divider_position(
    total: f64,
    panes: usize,
    thickness: f64,
    index: usize,
    target: usize,
) -> f64 {
    if index < target {
        index as f64 * thickness
    } else {
        total - (panes.saturating_sub(1).saturating_sub(index)) as f64 * thickness
    }
}

/// The divider moves that maximize `target`, **in order**, as `(index, position)`.
///
/// The order is not presentation. `setPosition:ofDividerAtIndex:` moves one divider and
/// resizes the two panes touching it, and AppKit clamps it to where those two — and only
/// those two — allow: one call can collapse the one pane beside the divider and no more.
/// So each side collapses from its far end inward, one pane per move, and a naive
/// "every divider to the edge, left to right" leaves the far panes where they were.
fn maximize_moves(total: f64, panes: usize, thickness: f64, target: usize) -> Vec<(usize, f64)> {
    let dividers = panes.saturating_sub(1);
    let position =
        |index: usize| maximized_divider_position(total, panes, thickness, index, target);
    // At most `panes - 1` moves, so one allocation of a few pairs per toggle per split.
    let mut moves = Vec::with_capacity(dividers);
    moves.extend((0..target.min(dividers)).map(|index| (index, position(index))));
    moves.extend(
        (target..dividers)
            .rev()
            .map(|index| (index, position(index))),
    );
    moves
}

/// How far `⌃⌘←`/`⌃⌘→` moves a divider.
///
/// Ghostty's default is `resize_split:<dir>,10`, in pixels; this is the same number in
/// points, which on a Retina display is twice the travel and on any display is roughly one
/// column of the grid at the sizes this app ships with. Small enough that holding the
/// chord is a smooth drag rather than a jump.
const RESIZE_SPLIT_STEP_POINTS: f64 = 10.0;

/// Which divider a `⌃⌘` arrow moves, and where it goes — `(index, position)`.
///
/// `None` when the split has no divider at all, which is the one-pane case.
///
/// The divider is the one after pane `pane` — its trailing edge — falling back to the one
/// before it for the last pane, which has no trailing divider. Both ends of the split are
/// hard limits, so the position is clamped into its neighbours' positions; the *pane*
/// minimum is not applied here on purpose, because AppKit's own
/// `constrainMinCoordinate:ofSubviewAt:` is what enforces it and duplicating it in two
/// places is how the two get to disagree.
fn divider_move(positions: &[f64], pane: usize, step: f64, total: f64) -> Option<(usize, f64)> {
    let last = positions.len().checked_sub(1)?;
    let divider = pane.min(last);
    let low = if divider == 0 {
        0.0
    } else {
        positions[divider - 1]
    };
    let high = positions.get(divider + 1).copied().unwrap_or(total);
    Some((divider, (positions[divider] + step).clamp(low, high)))
}

/// Where every divider of one split goes for an even share — `⌃⌘=`.
///
/// A position is the trailing edge of the pane before it, which is what
/// [`divider_positions`] reads and what `maximized_divider_position` writes, so pane `i`
/// ends at `(i + 1) * width + i * thickness`: `i + 1` panes and the `i` dividers already
/// passed. Empty for a split with one pane, which has nothing to even out.
fn equalize_moves(total: f64, panes: usize, thickness: f64) -> Vec<f64> {
    let dividers = panes.saturating_sub(1);
    if dividers == 0 {
        return Vec::new();
    }
    let width = (total - dividers as f64 * thickness) / panes as f64;
    (0..dividers)
        .map(|index| (index + 1) as f64 * width + index as f64 * thickness)
        .collect()
}

/// Puts one split's dividers on `targets`, and reports how many passes it took.
///
/// One pass is not always enough and no fixed order is either. `setPosition:` moves width
/// only between the two panes touching that divider, so a pane that has to grow by more
/// than its neighbour can give needs a divider further along to move first — and which side
/// that is depends on where the width is currently sitting, which after a maximize is one
/// answer for the split the pane is in and another for a split that was collapsed whole.
/// Sweeping until nothing moves is the answer that does not depend on knowing.
///
/// Bounded by one pass per divider, and it stops the moment a pass changes nothing, so the
/// ordinary restore costs one pass and the awkward ones two.
///
/// `positions` and `set` are the caller's, so the clamp doing the work here is AppKit's own
/// in the app and a model of it in the tests.
fn settle_dividers(
    targets: &[f64],
    positions: impl Fn() -> Vec<f64>,
    mut set: impl FnMut(usize, f64),
) -> usize {
    for pass in 1..=targets.len() {
        let before = positions();
        for (index, &target) in targets.iter().enumerate() {
            set(index, target);
        }
        let now = positions();
        if now == before || now == targets {
            return pass;
        }
    }
    targets.len()
}

/// Shares the split's length out equally between its panes.
///
/// Generalizes what the first split hard-coded as `width * 0.5`: with three panes that
/// constant would have wedged two of them into the left half.
fn even_dividers(split: &NSSplitView) {
    let panes = split.subviews().len();
    if panes < 2 {
        return;
    }
    let bounds = split.bounds();
    let total = if split.isVertical() {
        bounds.size.width
    } else {
        bounds.size.height
    };
    let thickness = split.dividerThickness();
    for index in 0..panes - 1 {
        split.setPosition_ofDividerAtIndex(
            divider_position(total, panes, thickness, index),
            index as isize,
        );
    }
}

#[cfg(test)]
mod tests {
    /// **J9's guard, and the reason no test in this repository ever fires a banner.**
    ///
    /// `UNUserNotificationCenter::currentNotificationCenter` raises for a process with no
    /// bundle identifier, and every test binary here is one. This calls the poster with a
    /// real notification and asserts only that it returns: reaching the framework at all
    /// would raise an Objective-C exception and take the `appkit` step with it.
    ///
    /// The control is the bundle check itself — if `bundleIdentifier` ever answers `Some`
    /// under `cargo test`, this test would start posting and the assertion below says so
    /// before the banner does.
    #[test]
    fn a_notification_from_an_unbundled_process_posts_nothing() {
        assert!(
            objc2_foundation::NSBundle::mainBundle().bundleIdentifier().is_none(),
            "the test binary has a bundle identifier — the notification guard is now live \
             in tests and this test is about to post a real banner"
        );
        super::post_desktop_notification(&mt_core::Notification {
            title: "mt".into(),
            body: "the build finished".into(),
        });
    }

    /// The bug the owner hit: in a split, `⌘←` and `⌘→` did nothing in the right pane.
    ///
    /// They are pane chords, and `performKeyEquivalent:` stops at the first view that
    /// claims one — the leftmost pane. Ungated, the left pane took the chord and sent
    /// Ctrl-A/Ctrl-E to *its* shell, so the focused pane never saw it. Everything in this
    /// group has the same shape, which is why the list is asserted rather than the one key
    /// that was reported.
    #[test]
    fn the_chords_that_act_on_one_pane_are_all_claimed_as_pane_chords() {
        let cmd = Modifiers { command: true, shift: false, control: false, option: false };
        // The reported case, both directions.
        assert!(claims_pane_chord(vk::LEFT, cmd, "", true, false));
        assert!(claims_pane_chord(vk::RIGHT, cmd, "", true, false));
        // The rest of the family — each one would otherwise run against the wrong shell.
        assert!(claims_pane_chord(vk::UP, cmd, "", true, false));
        assert!(claims_pane_chord(vk::DOWN, cmd, "", true, false));
        assert!(claims_pane_chord(vk::RETURN, cmd, "", true, false));
        for c in ["c", "v", "f", "k", "d", "[", "]"] {
            assert!(claims_pane_chord(0, cmd, c, true, false), "⌘{c} is a pane chord");
        }
        let shift = Modifiers { shift: true, ..cmd };
        assert!(claims_pane_chord(0, shift, "d", true, false), "⌘⇧D splits a pane");
        assert!(claims_pane_chord(0, shift, "p", true, false));
    }

    /// `⌘⌥` and an arrow move the keyboard *between* panes, so they are not a pane chord —
    /// they have their own claim, and folding them in here would have made the pane that
    /// already holds the keyboard the only one that could hand it over.
    #[test]
    fn moving_between_panes_is_not_itself_a_pane_chord() {
        let both = Modifiers { command: true, option: true, shift: false, control: false };
        assert!(!claims_pane_chord(vk::LEFT, both, "", false, false));
        assert!(!claims_pane_chord(vk::RIGHT, both, "", false, false));
        assert!(focus_direction(vk::LEFT, both).is_some());
    }

    /// The bug reported: `⌘,` opened Settings on the Russian layout only.
    ///
    /// Settings has no arm anywhere in `on_key` any more — the menu item owns the chord
    /// (by design) — so a pane claiming it here just swallows the keystroke with
    /// nothing behind it, silently, which is exactly what "does nothing" looks like from
    /// the keyboard. It went unnoticed because it only bites when
    /// `charactersIgnoringModifiers` for the physical comma key actually produces `","`,
    /// which is true for the US layout this app ships on and false for the Cyrillic one —
    /// so the chord "worked", by accident, only on the layout least likely to be default.
    #[test]
    fn settings_comma_is_never_a_pane_chord_so_the_menu_always_gets_it() {
        let cmd = Modifiers { command: true, shift: false, control: false, option: false };
        assert!(
            !claims_pane_chord(0, cmd, ",", true, false),
            "⌘, must reach NSApp.mainMenu on every layout, not just the ones where the \
             physical key's unshifted character happens not to be \",\""
        );
    }

    /// `⌘⇧R` means something only while the settings screen has the keyboard; claimed
    /// unconditionally it would have eaten a chord the terminal might want later.
    #[test]
    fn the_settings_reset_chord_is_only_claimed_while_that_screen_is_up() {
        let shift = Modifiers { command: true, shift: true, control: false, option: false };
        assert!(!claims_pane_chord(0, shift, "r", true, false));
        assert!(claims_pane_chord(0, shift, "r", true, true));
    }

    use super::STARTUP_GRACE_SECONDS;
    use super::divider_position;
    use super::claims_pane_chord;
    use super::input_loss_is_audible;
    use mt_gpu::grid::TITLEBAR_POINTS;
    use super::{
        AUTOSCROLL_FULL_TILT_POINTS, AUTOSCROLL_MAX_LINES, AUTOSCROLL_MIN_LINES, Button,
        ExitDisposition, FocusDirection, FontSizeChord, MouseEvent, NSEventModifierFlags,
        PaneRect, PaneRemoval, ReleaseOwed, ScrollHistoryKey, SplitPlacement, SplitSide,
        RESIZE_SPLIT_STEP_POINTS, TabTarget, autoscroll_lines_per_second,
        display_frame_delta, divider_move, equalize_moves, exit_disposition, focus_direction,
        font_size_chord, goto_tab, guard, is_maximize_chord,
        effective_option_mode, is_us_input_source_id, legacy_us_dead_key, link_hover_armed,
        maximize_moves, neighbour_pane, new_pane_slot, option_side_policy, pane_in_direction,
        pane_owns_caret, pane_removal,
        pane_to_focus_after_close, panic_message, release_report_cell, scroll_history_key,
        scroll_page_lines, selection_drag_started, selection_origin_at, settle_dividers,
        split_placement, tab_step, terminal_modifiers, text_input_owns_key, titlebar_contains_y,
        wants_mouse_moved, window_is_opaque, EffectiveOptionMode,
    };
    use super::{BellAction, bell_action};
    use super::{DEFAULT_TITLE, TitleUpdate, folder_label, title_update, window_title};
    use crate::keys::{Modifiers, vk};
    use mt_core::ChildExit;
    use mt_core::mouse::Tracking;

    /// Inside the grid nothing scrolls — this zero is what ends an autoscroll when the
    /// pointer comes back, and it has to be exactly zero rather than merely small.
    #[test]
    fn a_pointer_inside_the_grid_does_not_autoscroll() {
        assert_eq!(autoscroll_lines_per_second(0.0), 0.0);
    }

    /// Above the first row walks back through history; below the last walks forward.
    /// Getting the sign wrong scrolls away from the pointer, which reads as the drag
    /// fighting the hand.
    #[test]
    fn the_direction_follows_the_side_the_pointer_left_by() {
        assert!(
            autoscroll_lines_per_second(-1.0) > 0.0,
            "above the grid walks back through history"
        );
        assert!(
            autoscroll_lines_per_second(1.0) < 0.0,
            "below the grid walks forward"
        );
    }

    /// A drag that has only just crossed the edge creeps: this is the rate at which a
    /// user picks the line they meant.
    #[test]
    fn crossing_the_edge_starts_at_a_crawl() {
        let rate = autoscroll_lines_per_second(-0.5);
        assert!(
            (rate - AUTOSCROLL_MIN_LINES).abs() < 0.05,
            "just past the edge is the floor rate, got {rate}"
        );
    }

    /// It accelerates. A fixed rate is the thing this replaces.
    #[test]
    fn pushing_further_out_scrolls_faster() {
        let near = autoscroll_lines_per_second(-20.0);
        let mid = autoscroll_lines_per_second(-60.0);
        let far = autoscroll_lines_per_second(-110.0);
        assert!(near < mid && mid < far, "{near} {mid} {far}");
    }

    /// Squared, not linear: half way out buys a quarter of the range, so most of the
    /// pointer's travel is spent on the slow end where the choosing happens.
    #[test]
    fn the_ramp_spends_its_travel_on_the_slow_end() {
        let half = autoscroll_lines_per_second(-AUTOSCROLL_FULL_TILT_POINTS / 2.0);
        let range = AUTOSCROLL_MAX_LINES - AUTOSCROLL_MIN_LINES;
        assert!(
            (half - (AUTOSCROLL_MIN_LINES + range * 0.25)).abs() < 1e-9,
            "half the distance is a quarter of the range, got {half}"
        );
    }

    /// And it stops accelerating. Dragging to the far edge of a large display must not
    /// scroll a thousand lines a second.
    #[test]
    fn the_rate_is_capped_however_far_the_pointer_goes() {
        let at_tilt = autoscroll_lines_per_second(-AUTOSCROLL_FULL_TILT_POINTS);
        assert!((at_tilt - AUTOSCROLL_MAX_LINES).abs() < 1e-9);
        assert_eq!(autoscroll_lines_per_second(-4_000.0), at_tilt);
        assert_eq!(
            autoscroll_lines_per_second(4_000.0),
            -AUTOSCROLL_MAX_LINES,
            "and the same downwards"
        );
    }

    #[test]
    fn automatic_terminal_alt_is_limited_to_the_standard_us_sources() {
        assert!(is_us_input_source_id("com.apple.keylayout.US"));
        assert!(is_us_input_source_id("com.apple.keylayout.ABC"));
        assert!(!is_us_input_source_id("com.apple.keylayout.Danish"));
        assert!(!is_us_input_source_id("com.example.custom-layout"));
        use mt_core::settings::MacosOptionMode;
        assert_eq!(
            effective_option_mode(MacosOptionMode::Auto, true),
            EffectiveOptionMode::LegacyUs,
        );
        assert_eq!(
            effective_option_mode(MacosOptionMode::Auto, false),
            EffectiveOptionMode::Native,
        );
    }

    const VK_F: u16 = 0x03;

    #[test]
    fn native_option_text_belongs_to_the_input_method() {
        assert!(text_input_owns_key(
            false,
            NSEventModifierFlags::Option,
            VK_F,
            EffectiveOptionMode::Native,
        ));
    }

    #[test]
    fn terminal_alt_option_bypasses_the_input_method() {
        assert!(!text_input_owns_key(
            false,
            NSEventModifierFlags::Option,
            VK_F,
            EffectiveOptionMode::Esc,
        ));
    }

    #[test]
    fn native_option_characters_reach_the_legacy_encoder_without_escape() {
        let physical = Modifiers { option: true, ..Modifiers::default() };
        let native = terminal_modifiers(physical, EffectiveOptionMode::Native, VK_F);
        assert!(!native.option);
        for (character, expected) in [
            ("~", b"~".as_slice()),
            ("@", b"@".as_slice()),
            ("\\", b"\\".as_slice()),
            ("|", b"|".as_slice()),
            ("[", b"[".as_slice()),
            ("]", b"]".as_slice()),
            ("{", b"{".as_slice()),
            ("}", b"}".as_slice()),
            ("€", "€".as_bytes()),
        ] {
            assert_eq!(crate::keys::encode(VK_F, character, native).as_deref(), Some(expected));
        }

        let esc = terminal_modifiers(physical, EffectiveOptionMode::Esc, VK_F);
        assert_eq!(
            crate::keys::encode(VK_F, "'", esc).as_deref(),
            Some(b"\x1b'".as_slice()),
        );
    }

    #[test]
    fn automatic_us_preserves_its_five_dead_keys_and_meta_everywhere_else() {
        for key in [vk::E, vk::I, vk::U, vk::N, vk::GRAVE] {
            assert!(legacy_us_dead_key(NSEventModifierFlags::Option, key));
            assert!(text_input_owns_key(
                false,
                NSEventModifierFlags::Option,
                key,
                EffectiveOptionMode::LegacyUs,
            ));
        }
        assert!(!text_input_owns_key(
            false,
            NSEventModifierFlags::Option,
            VK_F,
            EffectiveOptionMode::LegacyUs,
        ));
    }

    #[test]
    fn chords_and_editing_keys_stay_terminal_keys_in_native_mode() {
        for extra in [NSEventModifierFlags::Control, NSEventModifierFlags::Command] {
            assert!(!text_input_owns_key(
                false,
                NSEventModifierFlags::Option | extra,
                VK_F,
                EffectiveOptionMode::Native,
            ));
        }
        assert!(!text_input_owns_key(
            false,
            NSEventModifierFlags::Option,
            vk::LEFT,
            EffectiveOptionMode::Native,
        ));
    }

    #[test]
    fn an_open_composition_owns_even_commit_and_cancel_keys() {
        assert!(text_input_owns_key(
            true,
            NSEventModifierFlags::Command | NSEventModifierFlags::Option,
            vk::LEFT,
            EffectiveOptionMode::Esc,
        ));
    }

    #[test]
    fn asymmetric_option_settings_follow_the_pressed_side() {
        use EffectiveOptionMode::{Esc, LegacyUs, Native};
        assert_eq!(option_side_policy(true, false, Esc, Native), Esc);
        assert_eq!(option_side_policy(false, true, Esc, Native), Native);
        assert_eq!(option_side_policy(true, true, LegacyUs, Esc), Esc);
        assert_eq!(option_side_policy(false, false, Esc, LegacyUs), Native);
    }

    #[test]
    fn mouse_dragged_reports_to_the_child_only_when_drag_is_actually_wanted() {
        let buttons_only = Tracking {
            buttons: true,
            drag: false,
            any_motion: false,
            sgr: false,
            ..Tracking::default()
        };
        assert!(
            !buttons_only.wants(MouseEvent::Drag),
            "button-only tracking (1000 alone) does not want Drag events"
        );
        assert!(
            buttons_only.active(),
            "…while still being active, which is what `mouse_tracking_active()` reported \
             and why the old gate swallowed the drag"
        );
        for wants_motion in [
            Tracking {
                drag: true,
                ..Tracking::default()
            },
            Tracking {
                any_motion: true,
                ..Tracking::default()
            },
        ] {
            assert!(wants_motion.wants(MouseEvent::Drag));
        }
    }

    /// The other half of the dead zone: the drag can only fall through to a local
    /// selection if the press that started it left an origin behind.
    #[test]
    fn a_press_the_child_took_still_remembers_where_it_started() {
        assert!(selection_origin_at([10.0, 20.0], Some((3, 4))).is_some());
        assert!(selection_origin_at([10.0, 20.0], None).is_none());
    }

    #[test]
    fn mouse_release_is_still_delivered_after_the_pointer_leaves_the_grid() {
        let mut owed = ReleaseOwed::default();
        owed.mark_pressed(Button::Left, (3, 4));
        let taken = owed.take_owed(Button::Left);
        assert_eq!(taken, Some((3, 4)));
        assert_eq!(
            release_report_cell(None, taken),
            Some((3, 4)),
            "a release over the titlebar or off the window still owes the child a report"
        );
    }

    #[test]
    fn a_release_inside_the_grid_reports_where_the_pointer_actually_is() {
        assert_eq!(
            release_report_cell(Some((1, 1)), Some((3, 4))),
            Some((1, 1))
        );
        assert_eq!(release_report_cell(None, None), None);
    }

    /// Taking the debt clears it, so the forced path cannot report a second release for
    /// a button whose release already went out.
    #[test]
    fn a_release_is_owed_at_most_once_per_press() {
        let mut owed = ReleaseOwed::default();
        owed.mark_pressed(Button::Left, (3, 4));
        assert!(owed.take_owed(Button::Left).is_some());
        assert!(owed.take_owed(Button::Left).is_none());
    }

    #[test]
    fn buttons_owe_their_releases_independently() {
        let mut owed = ReleaseOwed::default();
        owed.mark_pressed(Button::Right, (7, 8));
        assert!(owed.take_owed(Button::Left).is_none());
        assert_eq!(owed.take_owed(Button::Right), Some((7, 8)));
    }

    /// A drag keeps the fallback coordinate current, but must not invent a debt for a
    /// press the child never saw — tracking turned on mid-gesture would otherwise send a
    /// release with no matching press.
    #[test]
    fn a_drag_refreshes_an_owed_cell_without_creating_one() {
        let mut owed = ReleaseOwed::default();
        owed.note_drag(Button::Left, (5, 5));
        assert!(owed.take_owed(Button::Left).is_none());

        owed.mark_pressed(Button::Left, (3, 4));
        owed.note_drag(Button::Left, (5, 5));
        assert_eq!(owed.take_owed(Button::Left), Some((5, 5)));
    }

    /// Equal panes, whatever their number — and the dividers themselves take room.
    ///
    /// The first split hard-coded `width * 0.5`, which is right for two panes and wedges
    /// three into the left half. The arithmetic is here rather than at the AppKit call
    /// because this is where an off-by-one would live, and a window is a poor place to
    /// find one.
    #[test]
    fn dividers_share_the_split_out_evenly() {
        const TOTAL: f64 = 1000.0;
        const THICK: f64 = 1.0;

        // Two panes: the old constant, minus the divider's own half.
        assert!((divider_position(TOTAL, 2, THICK, 0) - 499.5).abs() < 1e-9);

        for panes in 2..8usize {
            let positions: Vec<f64> = (0..panes - 1)
                .map(|index| divider_position(TOTAL, panes, THICK, index))
                .collect();
            // Every pane the same width: the first, the ones between two dividers, and the
            // last, which runs to the far edge.
            let expected = (TOTAL - (panes - 1) as f64 * THICK) / panes as f64;
            let mut edge = 0.0;
            for (index, &position) in positions.iter().enumerate() {
                assert!(
                    (position - edge - expected).abs() < 1e-9,
                    "{panes} panes: pane {index} came out {:.3} wide, not {expected:.3}",
                    position - edge
                );
                edge = position + THICK;
            }
            assert!(
                (TOTAL - edge - expected).abs() < 1e-9,
                "{panes} panes: the last pane came out {:.3} wide, not {expected:.3}",
                TOTAL - edge
            );
        }
    }

    /// A split as widths, and what `setPosition:ofDividerAtIndex:` really does to them.
    ///
    /// AppKit moves the one divider and resizes the two panes touching it, clamped to what
    /// those two have between them: at the low end pane `index` reaches zero, at the high
    /// end pane `index + 1` does. Nothing further along the split moves at all. That clamp
    /// is why the two move lists have an order, so a test that only added up positions
    /// would pass with either order and prove nothing.
    struct Split {
        widths: Vec<f64>,
        thickness: f64,
    }

    impl Split {
        fn new(widths: &[f64], thickness: f64) -> Self {
            Self {
                widths: widths.to_vec(),
                thickness,
            }
        }

        fn total(&self) -> f64 {
            self.widths.iter().sum::<f64>()
                + (self.widths.len().saturating_sub(1)) as f64 * self.thickness
        }

        /// The leading edge of pane `index`.
        fn lead(&self, index: usize) -> f64 {
            self.widths[..index].iter().sum::<f64>() + index as f64 * self.thickness
        }

        fn positions(&self) -> Vec<f64> {
            (0..self.widths.len() - 1)
                .map(|index| self.lead(index) + self.widths[index])
                .collect()
        }

        fn set_position(&mut self, position: f64, index: usize) {
            let lead = self.lead(index);
            let pair = self.widths[index] + self.widths[index + 1];
            let taken = position.clamp(lead, lead + pair) - lead;
            self.widths[index] = taken;
            self.widths[index + 1] = pair - taken;
        }

        fn apply(&mut self, moves: &[(usize, f64)]) {
            for &(index, position) in moves {
                self.set_position(position, index);
            }
        }

        /// `settle_dividers` against this model of the clamp, in passes.
        fn settle(&mut self, targets: &[f64]) -> usize {
            // The borrow checker will not lend `self` to both closures, so the state moves
            // into a cell for the duration.
            let state = std::cell::RefCell::new(std::mem::take(&mut self.widths));
            let thickness = self.thickness;
            let model = |widths: &[f64]| Split::new(widths, thickness);
            let passes = settle_dividers(
                targets,
                || model(&state.borrow()).positions(),
                |index, position| {
                    let mut split = model(&state.borrow());
                    split.set_position(position, index);
                    *state.borrow_mut() = split.widths;
                },
            );
            self.widths = state.into_inner();
            passes
        }
    }

    /// Every other pane collapses to nothing and the target takes the rest, whichever pane
    /// it is and however many there are.
    #[test]
    fn a_maximize_gives_one_pane_the_whole_split() {
        const THICK: f64 = 1.0;
        for panes in 2..7usize {
            for target in 0..panes {
                let mut split = Split::new(&vec![100.0; panes], THICK);
                let total = split.total();
                split.apply(&maximize_moves(total, panes, THICK, target));
                for (index, width) in split.widths.iter().enumerate() {
                    let want = if index == target {
                        total - (panes - 1) as f64 * THICK
                    } else {
                        0.0
                    };
                    assert!(
                        (width - want).abs() < 1e-9,
                        "{panes} panes, maximizing {target}: pane {index} came out {width:.3}, \
                         not {want:.3}"
                    );
                }
            }
        }
    }

    /// The whole point of saving positions rather than recomputing an even layout: a
    /// window arranged 70/30 comes back 70/30.
    #[test]
    fn the_restore_is_exact_rather_than_even() {
        const THICK: f64 = 1.0;
        let mut split = Split::new(&[700.0, 299.0], THICK);
        let total = split.total();
        let saved = split.positions();
        assert_eq!(saved, vec![700.0]);

        split.apply(&maximize_moves(total, 2, THICK, 0));
        assert_eq!(split.widths, vec![999.0, 0.0]);

        assert_eq!(split.settle(&saved), 1, "one pass, for the ordinary shape");
        assert!((split.widths[0] - 700.0).abs() < 1e-9);
        assert!((split.widths[1] - 299.0).abs() < 1e-9);
        assert!(
            (split.widths[0] - divider_position(total, 2, THICK, 0)).abs() > 1.0,
            "an even restore would land at the midpoint, which is what this test is against"
        );
    }

    /// Why the restore sweeps rather than making one pass. Left to right, the first move
    /// has nothing on its far side to take from — every pane past it is still collapsed —
    /// so AppKit's clamp pins it where it is, and the pass after that is what finishes.
    #[test]
    fn a_restore_that_one_pass_cannot_reach_is_swept_until_it_is() {
        const THICK: f64 = 1.0;
        let start = [200.0, 300.0, 498.0];
        let saved = Split::new(&start, THICK).positions();
        let total = Split::new(&start, THICK).total();

        // The rightmost pane maximized, so both dividers end up stacked at the left edge.
        let mut split = Split::new(&start, THICK);
        split.apply(&maximize_moves(total, 3, THICK, 2));
        assert_eq!(split.widths, vec![0.0, 0.0, 998.0]);

        let mut once = Split::new(&split.widths, THICK);
        once.apply(
            &saved
                .iter()
                .copied()
                .enumerate()
                .collect::<Vec<(usize, f64)>>(),
        );
        assert_ne!(
            once.widths, start,
            "one pass leaves the first divider pinned"
        );

        assert_eq!(split.settle(&saved), 2, "and the second pass finishes it");
        for (index, want) in start.iter().enumerate() {
            assert!(
                (split.widths[index] - want).abs() < 1e-9,
                "pane {index} came back {:.3}, not {want:.3}",
                split.widths[index]
            );
        }
    }

    /// The other shape the sweep exists for: a split that was collapsed *whole* — a
    /// sibling of the maximized pane — comes back with an even share, because AppKit has
    /// no proportions left to scale. Neither direction alone reaches the layout from
    /// there: left to right the first divider hits its neighbour's edge, right to left it
    /// hits its own.
    #[test]
    fn a_split_flattened_to_an_even_share_is_swept_back_too() {
        const THICK: f64 = 1.0;
        for start in [[700.0, 100.0, 100.0], [100.0, 100.0, 700.0]] {
            let saved = Split::new(&start, THICK).positions();
            let even = (Split::new(&start, THICK).total() - 2.0 * THICK) / 3.0;
            let mut split = Split::new(&[even; 3], THICK);
            let passes = split.settle(&saved);
            assert!(passes <= 2, "{start:?} took {passes} passes");
            for (index, want) in start.iter().enumerate() {
                assert!(
                    (split.widths[index] - want).abs() < 1e-9,
                    "{start:?}: pane {index} came back {:.3}",
                    split.widths[index]
                );
            }
        }
    }

    /// A maximize of the only pane in a split that has none: no move may be produced that
    /// inverts the split, and a settle with nothing to settle is not a loop.
    #[test]
    fn a_split_with_one_pane_has_no_dividers_to_move() {
        assert!(maximize_moves(500.0, 1, 1.0, 0).is_empty());
        assert!(maximize_moves(500.0, 0, 1.0, 0).is_empty());
        assert_eq!(Split::new(&[500.0], 1.0).settle(&[]), 0);
    }

    /// Split Left is the same split with the two children the other way round — the new
    /// pane before the one being split, so the existing pane moves right.
    #[test]
    fn split_left_puts_the_new_pane_in_front_of_the_one_being_split() {
        assert_eq!(new_pane_slot(SplitSide::Right), 1);
        assert_eq!(new_pane_slot(SplitSide::Left), 0);
    }

    /// `⌘⇧↩` maximizes; `⌘⏎` folds. The fold arm does not look at shift, so without the
    /// shift test here the shifted chord would fold instead.
    #[test]
    fn the_maximize_chord_is_command_shift_return_and_nothing_near_it() {
        let cmd_shift = Modifiers {
            command: true,
            shift: true,
            ..Default::default()
        };
        assert!(is_maximize_chord(vk::RETURN, cmd_shift));
        assert!(
            !is_maximize_chord(
                vk::RETURN,
                Modifiers {
                    command: true,
                    ..Default::default()
                }
            ),
            "⌘⏎ is the fold toggle"
        );
        assert!(
            !is_maximize_chord(
                vk::RETURN,
                Modifiers {
                    command: true,
                    shift: true,
                    option: true,
                    ..Default::default()
                }
            ),
            "⌥ makes it another chord"
        );
        assert!(!is_maximize_chord(vk::KEYPAD_ENTER, cmd_shift));
        assert!(!is_maximize_chord(vk::TAB, cmd_shift));
    }

    /// `⌘=`/`⌘+` and `⌘-` share their unshifted base character with `charactersIgnoringModifiers`
    /// — the same reason `⌘]` and `⌘⇧]` both read as `"]"` above — so shift is not part of
    /// the match. `⌘0` resets. `⌥` on any of the three is a different chord (dead-key
    /// composition), so it must not be read as one of these.
    #[test]
    fn font_size_chord_reads_plus_minus_and_zero() {
        let cmd = Modifiers {
            command: true,
            ..Default::default()
        };
        assert_eq!(font_size_chord("=", cmd), Some(FontSizeChord::Grow));
        assert_eq!(
            font_size_chord(
                "=",
                Modifiers {
                    shift: true,
                    ..cmd
                }
            ),
            Some(FontSizeChord::Grow),
            "⌘+ arrives as ⌘= with shift set, same base character"
        );
        assert_eq!(font_size_chord("-", cmd), Some(FontSizeChord::Shrink));
        assert_eq!(font_size_chord("0", cmd), Some(FontSizeChord::Reset));
        assert_eq!(
            font_size_chord("=", Modifiers::default()),
            None,
            "no ⌘ at all"
        );
        assert_eq!(
            font_size_chord(
                "=",
                Modifiers {
                    option: true,
                    ..cmd
                }
            ),
            None,
            "⌥ makes it a different chord"
        );
        assert_eq!(font_size_chord("a", cmd), None);
    }

    /// **The row's own failure mode, as a test.** `R9f-01` added four chord families to a
    /// view that already answered two dozen, and a new `⌘`-anything can shadow a live one
    /// with no error anywhere — the chord simply starts doing the other thing.
    ///
    /// Every chord this app answered before the row is listed here by hand rather than
    /// derived, because deriving it from the same functions under test is how a sweep
    /// agrees with a bug. `claims_pane_chord` is the gate all of them pass through:
    /// `performKeyEquivalent:` returns its answer, and a chord it stops claiming falls to
    /// the menu bar or to the child instead of running.
    #[test]
    fn every_chord_that_worked_before_this_row_is_still_claimed() {
        let cmd = Modifiers { command: true, ..Modifiers::default() };
        let cmd_shift = Modifiers { command: true, shift: true, ..Modifiers::default() };
        // `(key_code, chars, mods, overlay)` — the shape `performKeyEquivalent:` builds.
        let live: &[(u16, &str, Modifiers, bool)] = &[
            (0, "k", cmd, false),        // ⌘K   clear screen and scrollback
            (0, "f", cmd, false),        // ⌘F   find panel
            (0, "c", cmd, false),        // ⌘C   copy
            (0, "v", cmd, false),        // ⌘V   paste
            (0, "d", cmd, false),        // ⌘D   split right
            (0, "[", cmd, false),        // ⌘[   previous pane
            (0, "]", cmd, false),        // ⌘]   next pane
            (0, "[", cmd_shift, false),  // ⌘⇧[  previous tab
            (0, "]", cmd_shift, false),  // ⌘⇧]  next tab
            (0, "p", cmd_shift, false),  // ⌘⇧P  command palette
            (0, "d", cmd_shift, false),  // ⌘⇧D  split (the axis it has)
            (0, "r", cmd_shift, true),   // ⌘⇧R  reset the settings section on screen
            (vk::UP, "", cmd, false),    // ⌘↑   previous command block
            (vk::DOWN, "", cmd, false),  // ⌘↓   next command block
            (vk::RETURN, "", cmd, false),      // ⌘⏎  fold
            (vk::RETURN, "", cmd_shift, false), // ⌘⇧⏎ maximize pane
            (vk::LEFT, "", cmd, false),  // ⌘←   Ctrl-A to the shell
            (vk::RIGHT, "", cmd, false), // ⌘→   Ctrl-E to the shell
            (vk::DELETE, "", cmd, false), // ⌘⌫  Ctrl-U to the shell
        ];
        for &(key_code, chars, mods, overlay) in live {
            let plain_command = mods.command && !mods.control && !mods.option;
            assert!(
                claims_pane_chord(key_code, mods, chars, plain_command, overlay),
                "the pane stopped claiming key {key_code} / {chars:?} / {mods:?}"
            );
        }

        // The three families claimed outside `claims_pane_chord`, each because a modifier
        // other than ⌘ is what makes the chord.
        for key in [vk::LEFT, vk::RIGHT, vk::UP, vk::DOWN] {
            let opt_cmd = Modifiers { command: true, option: true, ..Modifiers::default() };
            assert!(focus_direction(key, opt_cmd).is_some(), "⌥⌘ arrow {key}");
        }
        let ctrl = Modifiers { control: true, ..Modifiers::default() };
        assert_eq!(tab_step(vk::TAB, ctrl), Some(1), "⌃⇥");
        assert_eq!(
            tab_step(vk::TAB, Modifiers { shift: true, ..ctrl }),
            Some(-1),
            "⌃⇧⇥"
        );
        for chord in ["=", "-", "0"] {
            assert!(font_size_chord(chord, cmd).is_some(), "⌘{chord}");
        }
        assert!(is_maximize_chord(vk::RETURN, cmd_shift));
    }

    /// The View menu is a **badge**, not the live path — and this is what says so.
    ///
    /// `R9f-01` gave `⌘0`, `⌘=` and `⌘−` menu items. AppKit offers a key equivalent to the
    /// view tree before the menu, so as long as the pane claims them the chord still runs
    /// through `on_key` exactly as it did; stop claiming them and the menu silently
    /// becomes the live path for a chord that has worked from `keyDown:` all along.
    #[test]
    fn the_pane_still_takes_the_font_chords_ahead_of_the_new_menu_items() {
        let cmd = Modifiers { command: true, ..Modifiers::default() };
        for chord in ["=", "-", "0"] {
            assert!(
                claims_pane_chord(0, cmd, chord, true, false),
                "⌘{chord} must reach the pane before the View menu"
            );
        }
        // `⌘+` is `"="` with shift held: `charactersIgnoringModifiers` reports the base
        // character, which is why `font_size_chord` does not look at shift either.
        let cmd_shift = Modifiers { command: true, shift: true, ..Modifiers::default() };
        assert!(claims_pane_chord(0, cmd_shift, "=", true, false), "⌘+");
        // …and shift does not turn the other two into anything.
        assert!(!claims_pane_chord(0, cmd_shift, "-", true, false));
        assert!(!claims_pane_chord(0, cmd_shift, "0", true, false));
    }

    /// The new chords against the old ones, from the other side: no chord this row added
    /// is answered by a helper that already meant something else. `goto_tab` is the one
    /// with a real neighbour — `⌘0` is the font-size reset, one key along from `⌘9`.
    #[test]
    fn the_new_chords_shadow_none_of_the_old_ones() {
        let cmd = Modifiers { command: true, ..Modifiers::default() };
        for digit in ["1", "2", "3", "4", "5", "6", "7", "8", "9"] {
            assert!(goto_tab(digit, cmd).is_some(), "⌘{digit} is a tab");
            assert_eq!(font_size_chord(digit, cmd), None, "⌘{digit} is not the font size");
            assert!(
                !claims_pane_chord(0, cmd, digit, true, false),
                "⌘{digit} was not a pane chord before this row and must not become one"
            );
        }
        // And the reverse: the font-size keys are not tabs.
        for chord in ["=", "-", "0"] {
            assert_eq!(goto_tab(chord, cmd), None, "⌘{chord} stays the font size");
        }
    }

    /// `⌃⌘=`: even shares, and the arithmetic stated as what a user would measure —
    /// every pane the same width, every divider its own thickness.
    #[test]
    fn equalize_gives_every_pane_the_same_width() {
        let (total, thickness) = (900.0, 10.0);
        for panes in 2..=5usize {
            let targets = equalize_moves(total, panes, thickness);
            assert_eq!(targets.len(), panes - 1, "{panes} panes have {} dividers", panes - 1);
            let width = (total - (panes - 1) as f64 * thickness) / panes as f64;
            // The leading edge of pane i is the previous divider plus its thickness.
            let mut edge = 0.0;
            for (index, position) in targets.iter().enumerate() {
                assert!(
                    (position - (edge + width)).abs() < 1e-9,
                    "{panes} panes: divider {index} at {position}, want {}",
                    edge + width
                );
                edge = position + thickness;
            }
            assert!(
                (total - edge - width).abs() < 1e-9,
                "{panes} panes: the last pane is {} wide, want {width}",
                total - edge
            );
        }
    }

    /// One pane is already even. Empty rather than a divider at the far edge, which is
    /// what a naive `panes - 1` loop over an empty range would have produced anyway — but
    /// the `equalize_splits` caller reads the emptiness and skips the split entirely.
    #[test]
    fn a_split_with_one_pane_is_already_equal() {
        assert!(equalize_moves(900.0, 1, 10.0).is_empty());
        assert!(equalize_moves(900.0, 0, 10.0).is_empty());
    }

    /// Equalize and maximize share one convention — a position is the trailing edge of
    /// the pane before it — and the two were written a year apart. This is the test that
    /// says so: an even two-pane split puts its divider exactly where the width of one
    /// pane ends, which is the number `maximized_divider_position` counts from.
    #[test]
    fn equalize_and_maximize_measure_a_divider_the_same_way() {
        let (total, thickness) = (900.0, 10.0);
        let even = equalize_moves(total, 2, thickness);
        assert_eq!(even, vec![(total - thickness) / 2.0]);
        // Maximizing pane 0 puts the only divider at the far end, less the thickness of
        // the divider itself: pane 0 ends at 890 and pane 1 has nothing left. Same
        // coordinate space — a trailing edge — read from the other end.
        assert_eq!(
            maximize_moves(total, 2, thickness, 0),
            vec![(0, total - thickness)]
        );
    }

    /// The divider a `⌃⌘` arrow moves: the one on the focused pane's trailing edge.
    #[test]
    fn a_resize_arrow_moves_the_divider_after_the_focused_pane() {
        // Three panes, so two dividers, in a 900-point split.
        let positions = [300.0, 600.0];
        assert_eq!(
            divider_move(&positions, 0, RESIZE_SPLIT_STEP_POINTS, 900.0),
            Some((0, 310.0))
        );
        assert_eq!(
            divider_move(&positions, 1, -RESIZE_SPLIT_STEP_POINTS, 900.0),
            Some((1, 590.0))
        );
    }

    /// The last pane has no trailing divider, so it moves the one on its leading edge —
    /// without this the chord silently did nothing in the rightmost pane, which is where
    /// a right-hand split puts the keyboard the moment it is made.
    #[test]
    fn the_last_pane_moves_the_divider_before_it_instead() {
        let positions = [300.0, 600.0];
        assert_eq!(
            divider_move(&positions, 2, RESIZE_SPLIT_STEP_POINTS, 900.0),
            Some((1, 610.0))
        );
        // An index past the end cannot happen from `split_chain`, and still resolves
        // rather than panicking on the slice.
        assert_eq!(divider_move(&positions, 9, 0.0, 900.0), Some((1, 600.0)));
    }

    /// A one-pane split has no divider at all, and the chord is silent there — the same
    /// silence `focus_pane` uses when there is no other pane to move to.
    #[test]
    fn a_split_with_no_divider_has_nothing_to_move() {
        assert_eq!(divider_move(&[], 0, RESIZE_SPLIT_STEP_POINTS, 900.0), None);
    }

    /// Neither end of the split, and never past a neighbour. AppKit's own
    /// `constrainMinCoordinate:` holds the pane minimum; this holds the split's own edges,
    /// which AppKit would clamp too but which the arithmetic must not produce.
    #[test]
    fn a_divider_never_travels_past_its_neighbours() {
        let positions = [300.0, 600.0];
        assert_eq!(divider_move(&positions, 0, -1_000.0, 900.0), Some((0, 0.0)));
        assert_eq!(divider_move(&positions, 0, 1_000.0, 900.0), Some((0, 600.0)));
        assert_eq!(divider_move(&positions, 1, 1_000.0, 900.0), Some((1, 900.0)));
        assert_eq!(divider_move(&positions, 1, -1_000.0, 900.0), Some((1, 300.0)));
    }

    /// `⌘⇞`/`⌘⇟` are new; `⇧⇞`/`⇧⇟` and `⌘⇱`/`⌘⇲` are not, and the row's rule is that
    /// nothing may be taken away. This is the test that reddens if the new pair had been
    /// added by replacing the old one rather than beside it.
    #[test]
    fn both_paging_conventions_scroll_this_terminals_history() {
        let shift = Modifiers { shift: true, ..Modifiers::default() };
        let cmd = Modifiers { command: true, ..Modifiers::default() };
        assert_eq!(scroll_history_key(vk::PAGE_UP, shift), Some(ScrollHistoryKey::PageUp));
        assert_eq!(scroll_history_key(vk::PAGE_DOWN, shift), Some(ScrollHistoryKey::PageDown));
        assert_eq!(scroll_history_key(vk::PAGE_UP, cmd), Some(ScrollHistoryKey::PageUp));
        assert_eq!(scroll_history_key(vk::PAGE_DOWN, cmd), Some(ScrollHistoryKey::PageDown));
        assert_eq!(scroll_history_key(vk::HOME, cmd), Some(ScrollHistoryKey::Top));
        assert_eq!(scroll_history_key(vk::END, cmd), Some(ScrollHistoryKey::Bottom));
    }

    /// The combinations neither convention claims. `⇧⌘⇞` is the one the `!=` introduced
    /// and the one worth naming: it is not "both, so surely yes" — it is neither chord,
    /// and it stays the child's.
    #[test]
    fn neither_paging_chord_is_the_two_modifiers_together() {
        let both = Modifiers { shift: true, command: true, ..Modifiers::default() };
        assert_eq!(scroll_history_key(vk::PAGE_UP, both), None);
        assert_eq!(scroll_history_key(vk::PAGE_DOWN, both), None);
        assert_eq!(scroll_history_key(vk::PAGE_UP, Modifiers::default()), None, "bare ⇞ is the child's");
        for extra in [
            Modifiers { command: true, control: true, ..Modifiers::default() },
            Modifiers { command: true, option: true, ..Modifiers::default() },
        ] {
            assert_eq!(scroll_history_key(vk::PAGE_UP, extra), None);
            assert_eq!(scroll_history_key(vk::HOME, extra), None);
        }
    }

    /// `⌘1`…`⌘8` by position, `⌘9` last, and nothing else in the family.
    #[test]
    fn command_and_a_digit_picks_the_tab_by_position() {
        let cmd = Modifiers { command: true, ..Modifiers::default() };
        for (digit, index) in [("1", 0), ("2", 1), ("5", 4), ("8", 7)] {
            assert_eq!(goto_tab(digit, cmd), Some(TabTarget::Index(index)));
        }
        assert_eq!(goto_tab("9", cmd), Some(TabTarget::Last), "⌘9 is the last tab");
    }

    /// The two chords `⌘`-and-a-key already meant. `⌘0` is the font-size reset and must
    /// stay it — this is the shadowing the row exists to prevent, one key over.
    #[test]
    fn the_tab_digits_do_not_reach_for_the_font_reset_or_another_modifier() {
        let cmd = Modifiers { command: true, ..Modifiers::default() };
        assert_eq!(goto_tab("0", cmd), None, "⌘0 resets the font size");
        assert_eq!(goto_tab("=", cmd), None);
        assert_eq!(goto_tab("", cmd), None);
        assert_eq!(goto_tab("12", cmd), None, "one digit, not a string of them");
        assert_eq!(goto_tab("1", Modifiers::default()), None, "a bare 1 is the child's");
        for extra in [
            Modifiers { command: true, shift: true, ..Modifiers::default() },
            Modifiers { command: true, option: true, ..Modifiers::default() },
            Modifiers { command: true, control: true, ..Modifiers::default() },
        ] {
            assert_eq!(goto_tab("1", extra), None, "an extra modifier is another chord");
        }
    }

    /// `⌃⇥` forward, `⌃⇧⇥` back, and no other modifier combination is either of them —
    /// plain Tab above all is the child's, and always was.
    #[test]
    fn control_tab_walks_the_tabs_in_both_directions() {
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        assert_eq!(tab_step(vk::TAB, control), Some(1));
        assert_eq!(
            tab_step(
                vk::TAB,
                Modifiers {
                    shift: true,
                    ..control
                }
            ),
            Some(-1)
        );
        assert_eq!(
            tab_step(vk::TAB, Modifiers::default()),
            None,
            "plain Tab is the child's"
        );
        assert_eq!(
            tab_step(
                vk::TAB,
                Modifiers {
                    option: true,
                    ..control
                }
            ),
            None
        );
        assert_eq!(
            tab_step(
                vk::TAB,
                Modifiers {
                    command: true,
                    ..control
                }
            ),
            None
        );
        assert_eq!(tab_step(vk::RETURN, control), None);
    }

    #[test]
    fn display_delta_tracks_60_and_120_hz_ticks() {
        let at_120 = display_frame_delta(10.0, 10.0 + 1.0 / 120.0, 1.0 / 120.0);
        let at_60 = display_frame_delta(10.0, 10.0 + 1.0 / 60.0, 1.0 / 60.0);
        assert!((at_120 - 1.0 / 120.0).abs() < 1e-9);
        assert!((at_60 - 1.0 / 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_stale_display_timestamp_does_not_teleport_an_animation() {
        let dt = display_frame_delta(1.0, 10.0, 1.0 / 120.0);
        assert!((dt - 1.0 / 120.0).abs() < 1e-9);
    }

    /// A swallowed panic that logs only its callback name is a bug report with the
    /// evidence removed.
    #[test]
    fn a_swallowed_panic_keeps_its_message() {
        let literal = std::panic::catch_unwind(|| panic!("invariant broken")).unwrap_err();
        assert_eq!(panic_message(literal.as_ref()), "invariant broken");

        let formatted =
            std::panic::catch_unwind(|| panic!("slot {} is still in flight", 2)).unwrap_err();
        assert_eq!(
            panic_message(formatted.as_ref()),
            "slot 2 is still in flight"
        );
    }

    #[test]
    fn a_payload_that_is_not_a_string_is_described_rather_than_dropped() {
        let odd = std::panic::catch_unwind(|| std::panic::panic_any(7u32)).unwrap_err();
        assert_eq!(panic_message(odd.as_ref()), "<non-string panic payload>");
    }

    #[test]
    fn a_panicking_callback_returns_the_default_instead_of_unwinding() {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let value: u32 = guard("test", || panic!("boom"));
        std::panic::set_hook(hook);
        assert_eq!(value, 0);
    }

    #[test]
    fn selection_requires_a_real_pointer_drag() {
        assert!(!selection_drag_started([100.0, 80.0], [100.0, 80.0]));
        assert!(!selection_drag_started([100.0, 80.0], [102.0, 82.0]));
        assert!(selection_drag_started([100.0, 80.0], [103.0, 80.0]));
    }

    /// The first `⌘⇧D`: the pane is the window's whole content, and the split takes its
    /// place. Unchanged behaviour, asserted so the fix cannot have moved it.
    #[test]
    fn the_first_split_still_becomes_the_windows_content_view() {
        assert_eq!(split_placement(true, None), SplitPlacement::ContentView);
    }

    /// The bug. A pane already inside a split must subdivide *itself*: the old code
    /// replaced the window's content view every time, which released the split holding
    /// the other panes and took their live sessions off screen with it.
    #[test]
    fn a_pane_inside_a_split_subdivides_its_own_slot_instead_of_the_window() {
        for index in [0, 1, 7] {
            assert_eq!(
                split_placement(false, Some(index)),
                SplitPlacement::InParentSplit { index },
                "the new split belongs where the pane was, not over the whole window"
            );
        }
    }

    /// A pane that is neither the content view nor in a split — some future container, or
    /// a view already detached. Refusing is the point: the alternative is guessing where
    /// the result goes, and a wrong guess is a dropped session.
    #[test]
    fn a_pane_in_an_unknown_place_is_not_split_at_all() {
        assert_eq!(split_placement(false, None), SplitPlacement::Unknown);
    }

    /// The content view is asked about first. Its superview is the window's private frame
    /// view — not an `NSSplitView` — so a placement that consulted the parent first would
    /// refuse the very first split.
    #[test]
    fn being_the_content_view_outranks_having_a_parent() {
        assert_eq!(split_placement(true, Some(0)), SplitPlacement::ContentView);
    }

    /// `⌘W` in an unsplit window is the window's, not the pane's. Handing it back is what
    /// keeps the last close going down the path it always took — `NSWindow`'s own
    /// `performClose:`, with `windowWillClose:` tearing every pane down after it.
    #[test]
    fn closing_the_only_pane_in_a_window_is_closing_the_window() {
        assert_eq!(pane_removal(true, None, false, None), PaneRemoval::LastPane);
        // Even if it somehow had a split parent: being the content view is asked first,
        // for the same reason `split_placement` asks it first.
        assert_eq!(
            pane_removal(true, Some(2), false, Some(0)),
            PaneRemoval::LastPane
        );
    }

    /// One `⌘⇧D` then `⌘W`: the split is left holding one pane and a divider with nothing
    /// beyond it, so the survivor has to take the split's place as the window's content.
    #[test]
    fn the_survivor_of_the_last_split_becomes_the_windows_content_view() {
        assert_eq!(
            pane_removal(false, Some(2), true, None),
            PaneRemoval::CollapseIntoContentView
        );
    }

    /// The nested case, and the mirror of `a_pane_inside_a_split_subdivides_its_own_slot`:
    /// the survivor is lifted into the grandparent *in the parent's slot*, so the panes on
    /// either side keep their positions and the grandparent's dividers keep theirs.
    #[test]
    fn the_survivor_of_a_nested_split_takes_its_parents_slot() {
        for index in [0, 1, 7] {
            assert_eq!(
                pane_removal(false, Some(2), false, Some(index)),
                PaneRemoval::CollapseIntoGrandparent { index },
                "the survivor belongs where its split was, not at the end of the row"
            );
        }
    }

    /// A split with children to spare has nothing to collapse. Unreachable while
    /// `split_terminal` only builds two-child splits, and stated here so a three-child
    /// split would not silently take a collapse path written for two.
    #[test]
    fn a_split_with_other_children_left_just_loses_the_pane() {
        for siblings in [3, 4, 9] {
            assert_eq!(
                pane_removal(false, Some(siblings), true, None),
                PaneRemoval::RemoveFromSplit
            );
        }
    }

    /// Every shape nothing here builds. Refusing is the point: `⌘W` doing nothing can be
    /// pressed again, and a window closed with three live children in it cannot be undone.
    #[test]
    fn a_pane_in_an_unknown_place_is_not_closed_at_all() {
        // Not the content view and not in a split.
        assert_eq!(pane_removal(false, None, false, None), PaneRemoval::Unknown);
        // A two-child split that is neither the content view nor inside another split.
        assert_eq!(
            pane_removal(false, Some(2), false, None),
            PaneRemoval::Unknown
        );
        // A split holding this pane alone: collapsing it would leave an empty split as
        // somebody's only child.
        for siblings in [0, 1] {
            assert_eq!(
                pane_removal(false, Some(siblings), true, None),
                PaneRemoval::Unknown
            );
        }
    }

    /// Focus has to land somewhere: a window whose first responder was just removed makes
    /// *itself* first responder, and a window swallows keystrokes.
    #[test]
    fn focus_moves_to_the_pane_on_the_right_and_only_leftwards_at_the_end() {
        assert_eq!(pane_to_focus_after_close(3, 0), Some(1));
        assert_eq!(pane_to_focus_after_close(3, 1), Some(2));
        assert_eq!(
            pane_to_focus_after_close(3, 2),
            Some(1),
            "the last pane has no pane to its right"
        );
        assert_eq!(pane_to_focus_after_close(2, 0), Some(1));
        assert_eq!(
            pane_to_focus_after_close(1, 0),
            None,
            "the only pane closes the window; nothing is left to focus"
        );
        assert_eq!(pane_to_focus_after_close(0, 0), None);
    }

    /// The bell's two acts, and the one condition that separates them.
    ///
    /// `attention` exists for the build finishing in a tab nobody is looking at, so it is
    /// the mode that reads the window; `audible` deliberately does not, because a terminal
    /// bell that goes quiet while you are looking at it is not a bell. `off` is what this
    /// build did before the row and must stay silent under both states (`R9e-05`).
    #[test]
    fn the_bell_asks_about_the_window_only_where_that_is_the_whole_mode() {
        use mt_core::settings::BellMode;
        for key in [true, false] {
            assert_eq!(bell_action(BellMode::Off, key), None, "key = {key}");
            // `R9h-01`: the renderer draws this one. AppKit must do nothing, or a silent
            // bell is also an audible one.
            assert_eq!(
                bell_action(BellMode::Visual, key),
                None,
                "the visual bell reached AppKit, key = {key}"
            );
            assert_eq!(
                bell_action(BellMode::Audible, key),
                Some(BellAction::Beep),
                "key = {key}"
            );
        }
        assert_eq!(
            bell_action(BellMode::Attention, false),
            Some(BellAction::Attention),
            "a window nobody is looking at is the whole case for this mode"
        );
        assert_eq!(
            bell_action(BellMode::Attention, true),
            None,
            "the Dock was asked to bounce for the window the user is typing into"
        );
    }

    /// The window stays opaque at 100 % and only there.
    ///
    /// One comparison, three callers — `isOpaque`, the `NSWindow`'s own flag and the
    /// layer's — and the boundary is the whole of it: at 1.0 this build takes exactly the
    /// path it took before `window.opacity` existed, which is what lets the row ship
    /// without the frame-cost measurement its comment was written from (`R9e-06`).
    #[test]
    fn only_a_full_hundred_per_cent_leaves_the_window_opaque() {
        assert!(window_is_opaque(1.0));
        assert!(window_is_opaque(1.5), "a value past the top is still opaque");
        let (min, max, step) = mt_core::settings::range(mt_core::Field::WindowOpacity);
        assert!(window_is_opaque(max), "the row's own top stop is opaque");
        let mut stop = min;
        while stop < max - step / 2.0 {
            assert!(
                !window_is_opaque(stop),
                "{stop} is a translucent stop the window claims every pixel of"
            );
            stop += step;
        }
        assert!(!window_is_opaque(max - step));
    }

    /// `window.close_on_exit`, over the four answers it can change and the two it cannot.
    ///
    /// The row's own reason for existing (`R9e-03`): the setting must not reach the
    /// failed-start case. `Keep` prints "the shell exited before its first prompt", and a
    /// user who merely asked for panes to stay would otherwise be told that about a shell
    /// they dismissed at a prompt.
    #[test]
    fn close_on_exit_turns_a_close_into_a_stay_and_leaves_the_diagnosis_alone() {
        let ended = |close_on_exit| {
            exit_disposition(
                Some(ChildExit::Exited(0)),
                true,
                Some(600.0),
                close_on_exit,
            )
        };
        assert_eq!(ended(true), ExitDisposition::Close, "the shipped behaviour");
        assert_eq!(ended(false), ExitDisposition::Stay);

        // A signalled child is the same question with a different answer to `how`.
        assert_eq!(
            exit_disposition(Some(ChildExit::Signalled(9)), true, Some(600.0), false),
            ExitDisposition::Stay
        );
        // W2-24's case — no session to have an age — is a `Close` too, so the setting
        // reaches it.
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(0)), false, None, false),
            ExitDisposition::Stay
        );

        // The two it must not touch. A shell that died starting is kept whatever the row
        // says, and a child whose status has not landed is still `Wait`.
        for close_on_exit in [true, false] {
            assert_eq!(
                exit_disposition(Some(ChildExit::Exited(1)), false, Some(0.08), close_on_exit),
                ExitDisposition::Keep,
                "the failed-start diagnosis followed the setting"
            );
            assert_eq!(
                exit_disposition(None, true, Some(600.0), close_on_exit),
                ExitDisposition::Wait
            );
        }
    }

    /// A session that reached a prompt and ran for a while: the shell it grew old with.
    fn working(status: ChildExit) -> ExitDisposition {
        exit_disposition(Some(status), true, Some(600.0), true)
    }

    /// The owner's call: typing `exit` closes the terminal. Every code, not just zero — a
    /// shell left by `exit 7` was still left on purpose.
    #[test]
    fn a_child_that_exits_closes_its_terminal() {
        for code in [0, 1, 7, 127, 255] {
            assert_eq!(working(ChildExit::Exited(code)), ExitDisposition::Close);
        }
    }

    /// A killed shell closes too. Keeping its window and §1's footer was offered as a
    /// deviation from Ghostty and turned down, so this is the owner's call and not an
    /// oversight — the test exists to make a re-introduction deliberate.
    #[test]
    fn a_child_killed_by_a_signal_closes_its_terminal_as_well() {
        // SIGHUP, SIGINT, SIGKILL, SIGSEGV, SIGTERM.
        for signal in [1, 2, 9, 11, 15] {
            assert_eq!(
                working(ChildExit::Signalled(signal)),
                ExitDisposition::Close
            );
        }
    }

    /// A child gone for a pump or two with no status yet — `child_exited` latches on the
    /// reader's EOF before `waitpid` answers — reads the same as a session that never had
    /// a child, and neither may close a window.
    #[test]
    fn a_child_whose_status_has_not_landed_yet_closes_nothing() {
        assert_eq!(
            exit_disposition(None, true, Some(600.0), true),
            ExitDisposition::Wait
        );
        assert_eq!(
            exit_disposition(None, false, Some(0.05), true),
            ExitDisposition::Wait,
            "and a shell that has not reported a prompt yet is still only waiting"
        );
    }

    /// A pane in a split: the pane goes, the survivor takes the split's place, and the
    /// keyboard lands on it rather than on the window.
    #[test]
    fn an_exiting_pane_in_a_split_leaves_its_sibling_focused() {
        assert_eq!(working(ChildExit::Exited(0)), ExitDisposition::Close);
        assert_eq!(
            pane_removal(false, Some(2), true, None),
            PaneRemoval::CollapseIntoContentView
        );
        assert_eq!(pane_to_focus_after_close(2, 0), Some(1));
    }

    /// The pane that *is* the window: `close_pane` refuses it, which is what sends the
    /// close on to `NSWindow::performClose` — the tab case the owner reported.
    #[test]
    fn an_exiting_pane_that_is_the_whole_window_closes_the_window() {
        assert_eq!(working(ChildExit::Exited(0)), ExitDisposition::Close);
        assert_eq!(pane_removal(true, None, false, None), PaneRemoval::LastPane);
        assert_eq!(
            pane_to_focus_after_close(1, 0),
            None,
            "there is no sibling to focus; the neighbouring tab is AppKit's to pick"
        );
    }

    /// The hole W2-24 left, and the whole of Part B: a shell that execs fine and then dies
    /// on a broken `~/.zshrc` never reached a prompt, so the window stays with §1's footer
    /// and whatever the shell managed to print — instead of flashing and taking the app
    /// with it.
    #[test]
    fn a_shell_that_dies_before_its_first_prompt_keeps_its_window() {
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(1)), false, Some(0.08), true),
            ExitDisposition::Keep
        );
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(127)), false, Some(0.0), true),
            ExitDisposition::Keep,
            "127 is also what a shell returns for a command it could not find, which is \
             why the age and the missing prompt decide this and the status does not"
        );
        assert_eq!(
            exit_disposition(Some(ChildExit::Signalled(11)), false, Some(0.2), true),
            ExitDisposition::Keep,
            "a shell that crashed on its own config never started either"
        );
    }

    /// The feature W2-24 built, which this must not break: `exit` at a prompt closes the
    /// pane, however soon after the spawn it was typed.
    #[test]
    fn a_prompt_seen_closes_the_pane_however_young_the_session_is() {
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(0)), true, Some(0.2), true),
            ExitDisposition::Close,
            "a prompt was reported, so this shell was up and was dismissed"
        );
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(0)), true, Some(0.0), true),
            ExitDisposition::Close
        );
    }

    /// The fallback is for shells that report nothing, and it is a *young* session only.
    /// A terminal someone worked in for an hour and then killed closes like any other —
    /// the guard must not turn into "a shell with no integration never closes".
    #[test]
    fn a_shell_that_reports_no_prompt_still_closes_once_it_is_past_the_grace() {
        assert_eq!(
            exit_disposition(
                Some(ChildExit::Exited(0)),
                false,
                Some(STARTUP_GRACE_SECONDS + 0.01), true
            ),
            ExitDisposition::Close
        );
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(0)), false, Some(3_600.0), true),
            ExitDisposition::Close
        );
    }

    /// The grace is a floor, not a target: the measured cold start on this machine is
    /// 202 ms and the warm median 158 ms, so a real prompt lands an order of magnitude
    /// inside it. This pins the two sides of the boundary rather than the number itself.
    #[test]
    fn the_startup_grace_covers_a_real_shells_start_by_a_wide_margin() {
        assert!(
            STARTUP_GRACE_SECONDS > 0.202 * 5.0,
            "the guard has to outlast a cold start, or a slow broken rc still vanishes"
        );
        assert_eq!(
            exit_disposition(
                Some(ChildExit::Exited(1)),
                false,
                Some(STARTUP_GRACE_SECONDS - 0.01), true
            ),
            ExitDisposition::Keep
        );
        assert_eq!(
            exit_disposition(
                Some(ChildExit::Exited(1)),
                false,
                Some(STARTUP_GRACE_SECONDS), true
            ),
            ExitDisposition::Close,
            "the boundary itself is past the guard"
        );
    }

    /// No session at all has no age to judge, and nothing about it says a shell died
    /// starting: W2-24's answer, unchanged.
    #[test]
    fn a_status_with_no_session_behind_it_closes_as_it_always_did() {
        assert_eq!(
            exit_disposition(Some(ChildExit::Exited(0)), false, None, true),
            ExitDisposition::Close
        );
    }

    /// `⌘]` and `⌘[` cycle rather than stopping at the ends, which is what makes two
    /// panes reachable from each other with one chord.
    #[test]
    fn pane_navigation_wraps_in_both_directions() {
        assert_eq!(neighbour_pane(3, 0, 1), Some(1));
        assert_eq!(neighbour_pane(3, 2, 1), Some(0));
        assert_eq!(neighbour_pane(3, 0, -1), Some(2));
        assert_eq!(neighbour_pane(2, 1, 1), Some(0));
        assert_eq!(
            neighbour_pane(1, 0, 1),
            None,
            "an unsplit window has nowhere to go"
        );
        assert_eq!(neighbour_pane(3, 5, 1), None);
    }

    /// One `⌘D`: two panes side by side in an 800×600 window, with the divider AppKit
    /// draws between them. The fractional widths are what `adjustSubviews` really leaves.
    fn side_by_side() -> Vec<PaneRect> {
        vec![[0.0, 0.0, 399.5, 600.0], [400.5, 0.0, 399.5, 600.0]]
    }

    /// The chord itself. `⌥←` alone must stay with the shell — it is `ESC b`, readline's
    /// word motion — and bare `⌘←` is macOS's beginning-of-line.
    #[test]
    fn only_command_option_arrows_move_the_focus() {
        let cmd_option = Modifiers {
            command: true,
            option: true,
            ..Default::default()
        };
        assert_eq!(
            focus_direction(vk::LEFT, cmd_option),
            Some(FocusDirection::Left)
        );
        assert_eq!(
            focus_direction(vk::DOWN, cmd_option),
            Some(FocusDirection::Down)
        );
        let option_only = Modifiers {
            option: true,
            ..Default::default()
        };
        assert_eq!(
            focus_direction(vk::LEFT, option_only),
            None,
            "⌥← is the shell's word motion"
        );
        let command_only = Modifiers {
            command: true,
            ..Default::default()
        };
        assert_eq!(
            focus_direction(vk::LEFT, command_only),
            None,
            "⌘← is beginning-of-line"
        );
        assert_eq!(focus_direction(vk::RETURN, cmd_option), None);
    }

    /// The pair a single split makes, in both directions.
    #[test]
    fn an_arrow_crosses_the_divider_to_the_pane_beside_it() {
        let panes = side_by_side();
        assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(1));
        assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Left), Some(0));
    }

    /// No wrap-around: an arrow at the edge of the window does nothing, which is what
    /// every tiling terminal does. `⌘[`/`⌘]` are what cycle.
    #[test]
    fn an_arrow_at_the_edge_of_the_window_finds_nothing() {
        let panes = side_by_side();
        assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Left), None);
        assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Right), None);
        assert_eq!(
            pane_in_direction(&[[0.0, 0.0, 800.0, 600.0]], 0, FocusDirection::Right),
            None,
            "an unsplit window has nowhere to go"
        );
        assert_eq!(
            pane_in_direction(&panes, 7, FocusDirection::Left),
            None,
            "a focused index that is not in the list"
        );
    }

    /// Splits are vertical-only today, so up and down have nothing to find. A clean
    /// no-op rather than a panic or a jump sideways is the whole requirement.
    #[test]
    fn vertical_splits_have_no_pane_above_or_below() {
        let panes = side_by_side();
        for index in 0..panes.len() {
            assert_eq!(pane_in_direction(&panes, index, FocusDirection::Up), None);
            assert_eq!(pane_in_direction(&panes, index, FocusDirection::Down), None);
        }
    }

    /// Nearest edge first. The far pane shares the whole of the focused pane's height and
    /// still loses to the near one, or an arrow would skip the pane it is pointing at.
    #[test]
    fn the_nearer_pane_wins_even_when_a_farther_one_overlaps_more() {
        let panes = vec![
            [0.0, 0.0, 300.0, 200.0],
            // Ten points away, sharing only the top 50 of the focused pane.
            [310.0, 150.0, 100.0, 200.0],
            // A hundred away, sharing all 200.
            [400.0, 0.0, 100.0, 200.0],
        ];
        assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(1));
    }

    /// Two panes stacked beyond one divider: the edges are equidistant, so the tie goes to
    /// the one sharing most of the perpendicular axis — the pane the caret is beside.
    #[test]
    fn equidistant_panes_go_to_the_one_the_caret_is_beside() {
        let panes = vec![
            [0.0, 0.0, 300.0, 400.0],
            // The upper quarter.
            [301.0, 300.0, 200.0, 100.0],
            // The lower three quarters, which is what the caret is next to.
            [301.0, 0.0, 200.0, 300.0],
        ];
        assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), Some(2));
        // And from either of them, back to the one wide pane.
        assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Left), Some(0));
        assert_eq!(pane_in_direction(&panes, 2, FocusDirection::Left), Some(0));
        // Up and down work between the two that are actually stacked.
        assert_eq!(pane_in_direction(&panes, 2, FocusDirection::Up), Some(1));
        assert_eq!(pane_in_direction(&panes, 1, FocusDirection::Down), Some(2));
    }

    /// A pane offset diagonally shares no edge with the focused one. Moving to it would
    /// send the keyboard somewhere the arrow was not pointing.
    #[test]
    fn a_pane_touching_only_at_a_corner_is_not_a_neighbour() {
        let panes = vec![[0.0, 0.0, 300.0, 200.0], [301.0, 200.0, 300.0, 200.0]];
        assert_eq!(pane_in_direction(&panes, 0, FocusDirection::Right), None);
    }

    #[test]
    fn only_the_top_titlebar_band_starts_a_window_drag() {
        // Derived from the constant rather than restated: this asserts *where the band
        // ends*, which is a relationship, and the number that expresses it changes every
        // time the design of the titlebar does.
        let height = 772.0;
        let top_of_band = height - TITLEBAR_POINTS;
        assert!(!titlebar_contains_y(height, top_of_band - 0.1));
        assert!(titlebar_contains_y(height, top_of_band));
        assert!(titlebar_contains_y(height, height));
        assert!(!titlebar_contains_y(height, height + 0.1));
    }

    #[test]
    fn shift_page_up_and_down_are_the_terminals_own_chord() {
        let mods = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            scroll_history_key(vk::PAGE_UP, mods),
            Some(ScrollHistoryKey::PageUp)
        );
        assert_eq!(
            scroll_history_key(vk::PAGE_DOWN, mods),
            Some(ScrollHistoryKey::PageDown)
        );
    }

    /// `less`, `vim` and `htop` page themselves with a bare PageUp/PageDown, so the
    /// unshifted chord must not be claimed here — it has to reach `encode_with_cursor_mode`
    /// and, from there, the child.
    #[test]
    fn plain_page_up_and_down_are_left_for_the_child() {
        assert_eq!(scroll_history_key(vk::PAGE_UP, Modifiers::default()), None);
        assert_eq!(
            scroll_history_key(vk::PAGE_DOWN, Modifiers::default()),
            None
        );
    }

    #[test]
    fn command_home_and_end_jump_to_an_edge() {
        let mods = Modifiers {
            command: true,
            ..Modifiers::default()
        };
        assert_eq!(
            scroll_history_key(vk::HOME, mods),
            Some(ScrollHistoryKey::Top)
        );
        assert_eq!(
            scroll_history_key(vk::END, mods),
            Some(ScrollHistoryKey::Bottom)
        );
    }

    #[test]
    fn plain_home_and_end_are_left_for_the_child() {
        assert_eq!(scroll_history_key(vk::HOME, Modifiers::default()), None);
        assert_eq!(scroll_history_key(vk::END, Modifiers::default()), None);
    }

    /// Control belongs to a program's own bindings and Option is Meta — neither turns a
    /// PageUp or a Home into this terminal's scrollback chord, whatever else is held.
    #[test]
    fn control_or_option_is_never_the_terminals_own_chord() {
        for mods in [
            Modifiers {
                shift: true,
                control: true,
                ..Modifiers::default()
            },
            Modifiers {
                shift: true,
                option: true,
                ..Modifiers::default()
            },
            Modifiers {
                command: true,
                control: true,
                ..Modifiers::default()
            },
            Modifiers {
                command: true,
                option: true,
                ..Modifiers::default()
            },
        ] {
            assert_eq!(scroll_history_key(vk::PAGE_UP, mods), None);
            assert_eq!(scroll_history_key(vk::HOME, mods), None);
        }
    }

    /// Shift and Command together are neither chord cleanly — each half already means
    /// something on its own — so the combination is left alone rather than guessed at.
    #[test]
    fn shift_and_command_together_claim_neither_chord() {
        let mods = Modifiers {
            shift: true,
            command: true,
            ..Modifiers::default()
        };
        assert_eq!(scroll_history_key(vk::PAGE_UP, mods), None);
        assert_eq!(scroll_history_key(vk::HOME, mods), None);
    }

    #[test]
    fn a_page_leaves_one_line_in_common_with_the_page_before_it() {
        assert_eq!(scroll_page_lines(24), 23.0);
    }

    /// The floor a real window never reaches — this app's smallest grid is well above
    /// one row — but a test can still construct it, and paging must not divide by zero
    /// or go negative when it does.
    #[test]
    fn a_one_row_grid_still_pages_by_something() {
        assert_eq!(scroll_page_lines(1), 1.0);
        assert_eq!(scroll_page_lines(0), 1.0);
    }

    /// `⌘\`` picks a window by its tab's label, so the three tiers below are the whole of
    /// whether that label means anything.
    #[test]
    fn a_title_the_program_set_is_the_one_the_window_wears() {
        assert_eq!(
            window_title(Some("vim README.md"), Some("vim"), Some("src")),
            "vim README.md"
        );
    }

    #[test]
    fn without_a_title_the_window_takes_the_foreground_process_name() {
        assert_eq!(window_title(None, Some("zsh"), Some("src")), "zsh");
    }

    /// The state a bare `zsh` is in: no OSC 0/2 ever arrives and nothing has answered for
    /// the process either. This is the tier the shipped integrations actually reach — they
    /// emit OSC 7 on every prompt and OSC 0/2 never — so it is what a tab normally reads.
    #[test]
    fn with_neither_the_window_takes_the_folder_it_is_in() {
        assert_eq!(
            window_title(None, None, Some("metal-terminal")),
            "metal-terminal"
        );
    }

    /// Before the first prompt: the shell has started but has not reported a directory yet.
    #[test]
    fn with_nothing_at_all_the_window_keeps_the_apps_own_name() {
        assert_eq!(window_title(None, None, None), DEFAULT_TITLE);
    }

    /// The folder loses to a program that names itself — which is the reason it is fourth
    /// and not first. A tab reading `metal-terminal` while `vim README.md` is up would have
    /// thrown away the more specific answer.
    #[test]
    fn a_program_that_names_itself_still_beats_the_folder() {
        assert_eq!(
            window_title(Some("vim README.md"), None, Some("metal-terminal")),
            "vim README.md"
        );
    }

    #[test]
    fn a_folder_is_named_by_its_last_component_not_its_path() {
        assert_eq!(
            folder_label("/Users/alex/Documents/metal-terminal", Some("/Users/alex")),
            Some("metal-terminal")
        );
    }

    /// `~`, the way a prompt writes it — not `alex`, which names the account rather than
    /// the place, and not the whole path.
    #[test]
    fn the_home_directory_is_a_tilde() {
        assert_eq!(folder_label("/Users/alex", Some("/Users/alex")), Some("~"));
        assert_eq!(folder_label("/Users/alex/", Some("/Users/alex")), Some("~"));
        assert_eq!(folder_label("/Users/alex", Some("/Users/alex/")), Some("~"));
    }

    /// A subdirectory of home is *not* home, however much of the prefix it shares.
    #[test]
    fn a_directory_below_home_is_not_the_home_directory() {
        assert_eq!(
            folder_label("/Users/alexander", Some("/Users/alex")),
            Some("alexander")
        );
    }

    /// The root trims away to an empty string, and a tab labelled with nothing is the bug
    /// this branch exists to prevent.
    #[test]
    fn the_root_directory_is_named_by_its_slash() {
        assert_eq!(folder_label("/", None), Some("/"));
        assert_eq!(folder_label("///", None), Some("/"));
    }

    /// OSC 7 with a relative or empty path is malformed. Answering `None` sends the title
    /// down to the app's own name rather than putting nonsense in the tab.
    #[test]
    fn a_path_that_is_not_a_path_names_nothing() {
        assert_eq!(folder_label("", None), None);
    }

    /// `$HOME` unset — a launchd job, a stripped environment — must not make every folder
    /// look like home, and must not panic.
    #[test]
    fn a_missing_home_leaves_every_folder_named_normally() {
        assert_eq!(
            folder_label("/Users/alex", None),
            Some("alex"),
            "with no $HOME to compare against, home is just another directory"
        );
    }

    /// Programs clear a title by sending an empty one, so this is the ordinary case and not
    /// a malformed sequence.
    #[test]
    fn an_empty_title_falls_through_to_the_process_name() {
        assert_eq!(window_title(Some(""), Some("zsh"), None), "zsh");
    }

    /// The one `Renderer::title`'s own emptiness filter does not catch: a blank label is
    /// indistinguishable from no label in a tab strip.
    #[test]
    fn a_blank_title_is_no_title_either() {
        assert_eq!(window_title(Some("   \t "), Some("zsh"), None), "zsh");
        assert_eq!(window_title(Some(" \n"), None, None), DEFAULT_TITLE);
    }

    #[test]
    fn surrounding_space_is_trimmed_off_a_title_that_has_one() {
        assert_eq!(window_title(Some("  vim  "), None, None), "vim");
    }

    /// The performance argument in one assertion: a pump that finds the same title asks
    /// AppKit for nothing.
    #[test]
    fn a_title_that_has_not_changed_is_not_set_again() {
        assert_eq!(
            title_update(true, Some("vim"), None, None, Some("vim")),
            TitleUpdate::Unchanged
        );
    }

    #[test]
    fn a_title_that_changed_is_handed_on() {
        assert_eq!(
            title_update(true, Some("less"), None, None, Some("vim")),
            TitleUpdate::Set("less")
        );
    }

    #[test]
    fn the_first_pump_sets_the_title_it_finds() {
        assert_eq!(
            title_update(true, None, Some("zsh"), None, None),
            TitleUpdate::Set("zsh")
        );
    }

    /// Only the focused pane names the window; the others drop what they remember.
    #[test]
    fn an_unfocused_pane_neither_sets_nor_remembers_a_title() {
        assert_eq!(
            title_update(false, Some("vim"), None, None, Some("vim")),
            TitleUpdate::Forget
        );
    }

    /// Why `Forget` exists. Pane A sets "vim", focus moves to B which sets "zsh", focus
    /// comes back to A — whose title never changed. Without the forget, A would compare
    /// equal and leave the window reading "zsh".
    #[test]
    fn focus_coming_back_re_sets_a_title_that_never_changed() {
        assert_eq!(
            title_update(true, Some("vim"), None, None, None),
            TitleUpdate::Set("vim")
        );
    }

    /// ⌘ is the whole of the chord, because ⌘-click is the whole of the action.
    #[test]
    fn command_arms_the_link_hover() {
        assert!(link_hover_armed(NSEventModifierFlags::Command));
    }

    /// The state the terminal spends its life in. Detection is not free, and neither is
    /// the event stream that would have to feed it.
    #[test]
    fn no_modifier_leaves_the_link_hover_dark() {
        assert!(!link_hover_armed(NSEventModifierFlags::empty()));
        assert!(!link_hover_armed(NSEventModifierFlags::Shift));
        assert!(!link_hover_armed(
            NSEventModifierFlags::Option | NSEventModifierFlags::Control
        ));
    }

    /// A modifier riding along with ⌘ still arms it, because `mouseDown:` still opens the
    /// link. The affordance has to predict the click exactly or it is a lie either way.
    #[test]
    fn a_modifier_alongside_command_still_arms_it() {
        for extra in [
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Option,
            NSEventModifierFlags::Control,
        ] {
            assert!(
                link_hover_armed(NSEventModifierFlags::Command | extra),
                "⌘ with {extra:?} opens a link on click, so it must light one on hover"
            );
        }
    }

    /// The per-motion cost: nothing listening, no stream.
    #[test]
    fn an_idle_window_is_posted_no_mouse_moved_events() {
        assert!(!wants_mouse_moved(false, false, false));
    }

    /// Both clauses, separately — the ⌘ one was added on top of the panel's, not instead
    /// of it, and a panel open with ⌘ up still wants its row highlight.
    #[test]
    fn either_the_panel_or_command_turns_the_stream_on() {
        assert!(wants_mouse_moved(true, false, false), "an open panel wants them");
        assert!(wants_mouse_moved(false, true, false), "a held ⌘ wants them");
        assert!(wants_mouse_moved(false, false, true), "DECSET 1003 wants them");
        assert!(wants_mouse_moved(true, true, true));
    }

    /// Refused input is worth a sound only while there is still a child refusing it.
    ///
    /// The dead-session case is the one that matters: the design keeps that pane
    /// open to be scrolled, people type into it, and a beep per keystroke makes a held key
    /// into a machine gun. It is also the case a later edit is most likely to collapse
    /// back into a plain `!accepted`.
    #[test]
    fn only_a_live_child_refusing_input_is_worth_a_beep() {
        assert!(
            input_loss_is_audible(false, false),
            "a saturated queue loses real input and must say so"
        );
        assert!(
            !input_loss_is_audible(false, true),
            "a session that has ended has nothing left to lose"
        );
        assert!(!input_loss_is_audible(true, false), "accepted input is silent");
        assert!(!input_loss_is_audible(true, true));
    }

    /// The whole of the second job: in a split, exactly one pane draws a live caret.
    #[test]
    fn only_the_key_pane_draws_a_live_caret_in_a_split() {
        assert!(pane_owns_caret(true, 2));
        assert!(!pane_owns_caret(false, 2));
        assert!(!pane_owns_caret(false, 3));
    }

    /// And a window that was never split is untouched, whatever the keyboard is doing —
    /// an unfocused *window* is the pacer's business, not this one's.
    #[test]
    fn a_single_pane_window_always_owns_its_caret() {
        assert!(pane_owns_caret(true, 1));
        assert!(pane_owns_caret(false, 1));
        // A pane not yet in a window counts its own panes as none.
        assert!(pane_owns_caret(false, 0));
    }
}
