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

}

#[path = "view/panes.rs"]
mod panes;

#[path = "view/input.rs"]
mod input;

#[path = "view/geometry.rs"]
mod geometry;

pub use geometry::*;

#[cfg(test)]
#[path = "view/tests.rs"]
mod tests;
