//! Pane support that is not the view class itself: the Objective-C boundary guard,
//! desktop notifications, and the thin custom-tab and restoration-probe entry points.

use super::*;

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
pub(super) fn post_desktop_notification(notification: &mt_core::Notification) {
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

/// The message a panic carried, from the payload `catch_unwind` hands back.
///
/// `panic!` produces a `&'static str` for a literal and a `String` once it formats
/// arguments; anything else is a `panic_any` and only its type is knowable here.
pub(super) fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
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
pub(super) static GUARD_FAILURES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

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
pub(super) const GUARD_LOG_CAP: usize = 64;

pub(super) static GUARD_LOG: std::sync::Mutex<Vec<GuardFailure>> =
    std::sync::Mutex::new(Vec::new());

/// Takes the recorded detail and leaves the count alone, so [`guard_failures`] still reads
/// the true total afterwards.
pub fn drain_guard_failures() -> Vec<GuardFailure> {
    match GUARD_LOG.lock() {
        Ok(mut log) => std::mem::take(&mut log),
        // A panic while the log was held must not hide what else went wrong.
        Err(poisoned) => std::mem::take(&mut poisoned.into_inner()),
    }
}

pub(super) fn record_guard_failure(what: &'static str, kind: &'static str, message: String) {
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

impl TerminalView {
    /// Applies the existing drawable/display-link policy immediately on a custom-tab
    /// selection edge instead of waiting for the next 20 Hz model pump.
    pub(crate) fn sync_custom_tab_visibility(&self) {
        self.sync_window_state();
    }

    /// Recomputes the renderer's top reservation after the window-owned custom header
    /// changes height. The tab root stays full-size to carry the material substrate, so
    /// AppKit does not send this pane a frame-size edge on compact↔expanded transitions.
    pub(crate) fn sync_custom_header_geometry(&self) {
        self.resize_drawable();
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
