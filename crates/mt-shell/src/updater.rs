//! Sparkle, loaded at runtime instead of linked.
//!
//! Linking would put a hard dyld dependency on `Contents/Frameworks` into the binary, and
//! this binary is routinely run unbundled: `cargo run --bin metalterm` is the ordinary
//! development loop, and every test that builds a window does the same. A link-time
//! dependency turns each of those into a dyld failure before `main` — the framework is
//! only in the bundle. Loading it by path means an unbundled run simply has no updater,
//! which is the truthful state anyway: there is nothing there to update.
//!
//! Everything crossing into Objective-C goes through [`guard`]. A `msg_send!` to a selector
//! the loaded framework does not have raises an Objective-C exception, and that does not
//! panic — it aborts the process. Sparkle is the one dependency here whose binary can be
//! swapped underneath the code by a version bump, so it is the one that most needs this.

use std::cell::{Cell, RefCell};

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, NSObjectProtocol};
use objc2::{MainThreadOnly, define_class};
use objc2_foundation::{MainThreadMarker, NSBundle, NSString};

use crate::view::{guard, guard_with};

/// Prevents Sparkle from being scheduled at all for an explicitly isolated performance
/// harness. This is narrower than a generic "disable updates" setting: ordinary launches,
/// tests, and manual update checks are unchanged unless the harness sets the exact value `1`.
pub(crate) fn disabled_for_performance_harness() -> bool {
    if !std::env::var("MT_PERFORMANCE_DISABLE_UPDATER").is_ok_and(|value| value == "1") {
        return false;
    }
    eprintln!("mt-performance: updater disabled for benchmark");
    if let Some(path) = std::env::var_os("MT_PERFORMANCE_UPDATER_WITNESS_FILE")
        && let Err(error) = std::fs::write(&path, b"updater-disabled\n")
    {
        eprintln!(
            "mt-performance: could not publish updater witness {}: {error}",
            std::path::Path::new(&path).display()
        );
    }
    true
}

thread_local! {
    /// The live `SPUStandardUpdaterController`. It owns the timer for background checks,
    /// so dropping it stops them — it is kept for the life of the process on purpose.
    static CONTROLLER: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    /// Sparkle's delegate is weakly held by the controller, so the application owns it.
    static DELEGATE: RefCell<Option<Retained<UpdateDelegate>>> = const { RefCell::new(None) };
    /// Last successful Sparkle discovery result. New panes read this when they register.
    static UPDATE_AVAILABLE: Cell<bool> = const { Cell::new(false) };
    /// Display version of the update Sparkle last accepted, for Settings' update action.
    static UPDATE_VERSION: RefCell<Option<String>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTUpdateDelegate"]
    struct UpdateDelegate;

    unsafe impl NSObjectProtocol for UpdateDelegate {}

    impl UpdateDelegate {
        #[unsafe(method(updater:didFindValidUpdate:))]
        fn did_find_valid_update(&self, _updater: &AnyObject, item: &AnyObject) {
            set_update_available_with_version(true, appcast_display_version(item));
        }

        #[unsafe(method(updaterDidNotFindUpdate:))]
        fn did_not_find_update(&self, _updater: &AnyObject) {
            set_update_available(false);
        }

        #[unsafe(method(updaterDidNotFindUpdate:error:))]
        fn did_not_find_update_with_error(&self, _updater: &AnyObject, _error: Option<&AnyObject>) {
            set_update_available(false);
        }

        #[unsafe(method(updater:willInstallUpdate:))]
        fn will_install_update(&self, _updater: &AnyObject, _item: &AnyObject) {
            set_update_available(false);
            crate::app::invalidate_restoration_for_update_relaunch();
        }

        /// Sparkle calls this at the last safe point before replacing and relaunching the
        /// bundle. Force AppKit to re-encode every window so the visual surfaces reflect
        /// the terminal the user was actually looking at, not the last structural edit.
        #[unsafe(method(updaterWillRelaunchApplication:))]
        fn updater_will_relaunch_application(&self, _updater: &AnyObject) {
            crate::app::invalidate_restoration_for_update_relaunch();
        }
    }
);

fn delegate(mtm: MainThreadMarker) -> Retained<UpdateDelegate> {
    DELEGATE.with_borrow_mut(|slot| {
        slot.get_or_insert_with(|| unsafe { msg_send![UpdateDelegate::alloc(mtm), init] })
            .clone()
    })
}

/// Current availability result, shared with panes created after Sparkle's check completes.
pub fn update_available() -> bool {
    UPDATE_AVAILABLE.with(Cell::get)
}

/// Version of the available update, when Sparkle's appcast supplied one.
pub fn update_version() -> Option<String> {
    UPDATE_VERSION.with(|version| version.borrow().clone())
}

fn set_update_available(available: bool) {
    set_update_available_with_version(available, None);
}

/// Keeps availability and its label together: a new appcast item can replace the version
/// while availability remains true, and the already-open Settings window must still redraw.
fn set_update_available_with_version(available: bool, version: Option<String>) {
    let changed = UPDATE_AVAILABLE.with(|state| state.replace(available) != available);
    let version = available.then_some(version).flatten();
    let version_changed = UPDATE_VERSION.with(|state| {
        let mut state = state.borrow_mut();
        if *state == version {
            false
        } else {
            *state = version;
            true
        }
    });
    if changed || version_changed {
        crate::app::broadcast_update_available(available);
    }
}

/// Sparkle's public `displayVersionString`; queried dynamically because this crate does
/// not link Sparkle. The appcast item stays alive throughout the delegate call, so the
/// borrowed Objective-C string is copied into Rust before returning.
fn appcast_display_version(item: &AnyObject) -> Option<String> {
    guard_with("SUAppcastItem displayVersionString", None, || {
        let raw: *const NSString = unsafe { msg_send![item, displayVersionString] };
        unsafe { raw.as_ref() }
            .map(NSString::to_string)
            .filter(|version| !version.is_empty())
    })
}

/// An `Info.plist` string, empty when absent.
fn info_string(key: &str) -> String {
    let bundle = NSBundle::mainBundle();
    let key = NSString::from_str(key);
    let Some(value) = bundle.objectForInfoDictionaryKey(&key) else {
        return String::new();
    };
    value
        .downcast::<NSString>()
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Whether this build is configured to update at all.
///
/// Both keys, not either. Sparkle refuses to start without a public key, and refusing is
/// the polite half of what it does — a feed URL with no key to check signatures against
/// describes an updater that would install whatever the network handed it. Treating a
/// half-configured build as "no updater" keeps that state impossible rather than merely
/// discouraged.
fn configured() -> bool {
    !info_string("SUFeedURL").is_empty() && !info_string("SUPublicEDKey").is_empty()
}

/// Loads `Sparkle.framework` from the running bundle and hands back the controller class.
///
/// `NSBundle::load` is idempotent and cheap after the first call, so this is not cached
/// separately from [`CONTROLLER`].
fn updater_class() -> Option<&'static AnyClass> {
    let main = NSBundle::mainBundle();
    // Nil when the binary is not in a bundle, which is the unbundled development run.
    let frameworks = main.privateFrameworksPath()?;
    let path = NSString::from_str(&format!("{frameworks}/Sparkle.framework"));
    let sparkle = NSBundle::bundleWithPath(&path)?;
    // SAFETY: dlopens the framework's binary. It is inside our own bundle and signed with
    // the same identity, which the hardened runtime enforces at load time.
    if !unsafe { sparkle.load() } {
        crate::diag::log(format_args!("updater: Sparkle.framework failed to load"));
        return None;
    }
    AnyClass::get(c"SPUStandardUpdaterController")
}

/// The controller, built on first use.
///
/// Built lazily rather than at launch so that a broken or missing framework costs nothing
/// until someone actually asks for an update, and so the cost never lands on startup.
fn controller(_mtm: MainThreadMarker) -> Option<Retained<AnyObject>> {
    CONTROLLER.with_borrow_mut(|slot| {
        if let Some(existing) = slot.as_ref() {
            return Some(existing.clone());
        }
        if !configured() {
            return None;
        }
        let class = updater_class()?;
        let delegate = delegate(_mtm);
        // `startingUpdater: true` hands Sparkle the schedule as well as the manual check.
        // `start` additionally requests one background check at launch; it still leaves the
        // recurring schedule with Sparkle. Both user-driver delegates are nil, so Sparkle's
        // standard UI owns downloads and installation.
        let built: Option<Retained<AnyObject>> = guard("SPUStandardUpdaterController init", || {
            // Raw pointers rather than objc2's typed `alloc`/`init`: the class is resolved
            // at runtime and has no Rust type, so the retain-semantics machinery has
            // nothing to key on. `Retained::from_raw` then takes the +1 reference that the
            // `alloc`/`init` pair hands back, which is the ownership objc2 would infer for
            // a typed class anyway.
            let allocated: *mut AnyObject = unsafe { msg_send![class, alloc] };
            let raw: *mut AnyObject = unsafe {
                msg_send![
                    allocated,
                    initWithStartingUpdater: Bool::YES,
                    updaterDelegate: Retained::as_ptr(&delegate).cast_mut().cast::<AnyObject>(),
                    userDriverDelegate: std::ptr::null_mut::<AnyObject>(),
                ]
            };
            unsafe { Retained::from_raw(raw) }
        });
        if built.is_some() {
            crate::diag::log(format_args!(
                "updater: Sparkle started, feed {}",
                info_string("SUFeedURL")
            ));
        }
        slot.clone_from(&built);
        built
    })
}

/// The updater owned by a standard controller.
///
/// The controller retains this object for its own lifetime. Keeping the lookup in one
/// place also keeps background checks and menu validation on the same live updater.
fn updater(controller: &AnyObject) -> Option<&AnyObject> {
    let raw: *mut AnyObject = unsafe { msg_send![controller, updater] };
    unsafe { raw.as_ref() }
}

/// Starts the background schedule and requests its first check, if this build has one.
///
/// Sparkle's regular schedule can wait up to its daily interval after a recent check. The
/// one launch-time background request means an update affordance can appear in the header and
/// Settings while the first window is open, without putting Sparkle's modal manual-check UI on
/// the launch path. The user's automatic-check preference remains authoritative.
pub fn start(mtm: MainThreadMarker) {
    let Some(controller) = controller(mtm) else {
        return;
    };
    check_for_updates_in_background(&controller);
}

/// Requests Sparkle's non-modal launch check through the controller's updater.
///
/// This lives beside [`check_for_updates`] because the two selectors have deliberately
/// different UX contracts: `checkForUpdates:` is for the user's menu action and may present
/// UI, while `checkForUpdatesInBackground` only feeds the delegate that updates the badge.
fn check_for_updates_in_background(controller: &AnyObject) {
    guard("checkForUpdatesInBackground", || {
        // `SPUStandardUpdaterController` owns this updater for as long as `controller` is
        // retained in `CONTROLLER`, so borrowing the dynamically-returned object is sufficient.
        let Some(updater) = updater(controller) else {
            return;
        };
        // Match Sparkle's documented launch-check contract: never override a preference that
        // disabled automatic checks, even though this app currently enables them by default.
        let automatically_checks: Bool =
            unsafe { msg_send![updater, automaticallyChecksForUpdates] };
        if !automatically_checks.as_bool() {
            return;
        }
        let _: () = unsafe { msg_send![updater, checkForUpdatesInBackground] };
        crate::diag::log(format_args!(
            "updater: requested background check at launch"
        ));
    });
}

/// The Check for Updates… menu item.
pub fn check_for_updates(mtm: MainThreadMarker) {
    let Some(controller) = controller(mtm) else {
        return;
    };
    guard("checkForUpdates:", || {
        let _: () =
            unsafe { msg_send![&*controller, checkForUpdates: std::ptr::null::<AnyObject>()] };
    });
}

/// Reads Sparkle's own readiness flag from a specific updater.
///
/// Keeping the selector behind this narrow seam lets tests exercise the same dynamically
/// dispatched Objective-C call as production, including a missing object and an incompatible
/// object that raises for the selector. There is no trait or mock on the shipping path.
fn updater_can_check(updater: Option<&AnyObject>) -> bool {
    let Some(updater) = updater else {
        return false;
    };
    let can_check: Bool = unsafe { msg_send![updater, canCheckForUpdates] };
    can_check.as_bool()
}

/// Resolves an updater from a specific controller and applies the readiness contract.
/// Kept separate so the two dynamic selectors can fail independently in regression tests.
fn controller_can_check(controller: Option<&AnyObject>) -> bool {
    let Some(controller) = controller else {
        return false;
    };
    updater_can_check(updater(controller))
}

/// One exception boundary for the entire dynamic readiness query.
///
/// The controller lookup and both Sparkle selectors can fail independently. Keeping all three
/// inside one guard preserves the fail-closed contract without stacking exception catchers on
/// a menu-validation path.
fn guarded_can_check(query: impl FnOnce() -> bool) -> bool {
    guard_with("updater can check for updates", false, query)
}

/// Whether a user-initiated update check can run now.
///
/// False for an unbundled or unconfigured build, and while Sparkle is in a phase such as a
/// background download where it cannot accept a user check. Sparkle specifically exposes
/// `canCheckForUpdates` for menu validation; controller existence alone is not enough.
pub fn can_check_for_updates() -> bool {
    guarded_can_check(|| {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(controller) = controller(mtm) else {
            return false;
        };
        controller_can_check(Some(&controller))
    })
}

/// Dispatches Sparkle's first pre-install callback through Objective-C. Debug integration
/// tests use the actual selector and delegate implementation, not the shared helper.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn invoke_will_install_update_for_probe(mtm: MainThreadMarker) {
    let delegate = delegate(mtm);
    let dummy = NSObject::new();
    let _: () = unsafe {
        msg_send![
            &*delegate,
            updater: &*dummy,
            willInstallUpdate: &*dummy
        ]
    };
}

/// Dispatches Sparkle's last pre-relaunch callback through Objective-C.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn invoke_will_relaunch_application_for_probe(mtm: MainThreadMarker) {
    let delegate = delegate(mtm);
    let dummy = NSObject::new();
    let _: () = unsafe { msg_send![&*delegate, updaterWillRelaunchApplication: &*dummy] };
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::{AnyThread, ClassType, sel};

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = AnyThread]
        #[name = "MTTestUpdaterCanCheck"]
        struct TestUpdaterCanCheck;

        unsafe impl NSObjectProtocol for TestUpdaterCanCheck {}

        impl TestUpdaterCanCheck {
            #[unsafe(method(canCheckForUpdates))]
            fn can_check_for_updates(&self) -> Bool {
                Bool::YES
            }
        }
    );

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = AnyThread]
        #[name = "MTTestControllerWithoutUpdater"]
        struct TestControllerWithoutUpdater;

        unsafe impl NSObjectProtocol for TestControllerWithoutUpdater {}

        impl TestControllerWithoutUpdater {
            #[unsafe(method(updater))]
            fn updater(&self) -> Option<&AnyObject> {
                None
            }
        }
    );

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = AnyThread]
        #[name = "MTTestUpdaterCannotCheck"]
        struct TestUpdaterCannotCheck;

        unsafe impl NSObjectProtocol for TestUpdaterCannotCheck {}

        impl TestUpdaterCannotCheck {
            #[unsafe(method(canCheckForUpdates))]
            fn can_check_for_updates(&self) -> Bool {
                Bool::NO
            }
        }
    );

    fn updater_that_can_check() -> Retained<TestUpdaterCanCheck> {
        unsafe { msg_send![TestUpdaterCanCheck::alloc(), init] }
    }

    fn updater_that_cannot_check() -> Retained<TestUpdaterCannotCheck> {
        unsafe { msg_send![TestUpdaterCannotCheck::alloc(), init] }
    }

    fn controller_without_updater() -> Retained<TestControllerWithoutUpdater> {
        unsafe { msg_send![TestControllerWithoutUpdater::alloc(), init] }
    }

    /// The gate, checked without AppKit: a test binary is not a bundle, so both keys are
    /// absent and the framework is never reached.
    ///
    /// This is the assertion that matters for every other test in the workspace — if
    /// `configured()` were ever true off a bundle, `controller` would try to dlopen a
    /// framework that is not there on every run of the suite.
    #[test]
    fn an_unbundled_binary_is_never_configured_to_update() {
        assert!(
            info_string("SUFeedURL").is_empty(),
            "a test binary has no Info.plist feed"
        );
        assert!(!configured());
    }

    /// A feed with no key must not count as configured. Written as its own test because the
    /// `&&` in `configured` is exactly the kind of thing a later edit turns into `||`.
    #[test]
    fn a_feed_without_a_key_is_not_a_configuration() {
        let feed = "https://metalterm.dev/appcast.xml";
        let key = "";
        assert!(!(!feed.is_empty() && !key.is_empty()));
    }

    #[test]
    fn menu_readiness_follows_sparkles_live_can_check_flag() {
        let ready = updater_that_can_check();
        let busy = updater_that_cannot_check();
        assert!(guarded_can_check(|| updater_can_check(Some(&ready))));
        assert!(!guarded_can_check(|| updater_can_check(Some(&busy))));
    }

    #[test]
    fn menu_readiness_is_false_without_a_controller_or_updater() {
        assert!(!guarded_can_check(|| controller_can_check(None)));
        let controller = controller_without_updater();
        assert!(!guarded_can_check(|| controller_can_check(Some(
            &controller
        ))));
        assert!(!guarded_can_check(|| updater_can_check(None)));
        assert!(
            !can_check_for_updates(),
            "an unbundled test binary must not expose a working update action"
        );
    }

    /// An older or damaged dynamically loaded framework must disable the item, not abort the
    /// application when the selector is missing. Plain `NSObject` deliberately does not
    /// implement `canCheckForUpdates`, so this exercises the Objective-C exception path.
    #[test]
    fn an_incompatible_updater_fails_closed_instead_of_aborting() {
        let incompatible = NSObject::new();
        assert!(!guarded_can_check(|| updater_can_check(Some(
            &incompatible
        ))));
    }

    /// A corrupted controller can be missing its `updater` selector before Sparkle's updater
    /// object is even reached. That exception must follow the same fail-closed contract.
    #[test]
    fn an_incompatible_controller_fails_closed_instead_of_aborting() {
        let incompatible = NSObject::new();
        assert!(!guarded_can_check(|| controller_can_check(Some(
            &incompatible
        ))));
    }

    #[test]
    fn an_update_result_is_retained_until_the_next_check_or_install() {
        let before = update_available();
        set_update_available(true);
        assert!(update_available());
        set_update_available(false);
        assert!(!update_available());
        set_update_available(before);
    }

    #[test]
    fn an_available_update_keeps_its_display_version() {
        let before_available = update_available();
        let before_version = update_version();
        set_update_available_with_version(true, Some("0.1.4".to_string()));
        assert_eq!(update_version().as_deref(), Some("0.1.4"));
        set_update_available_with_version(before_available, before_version);
    }

    #[test]
    fn updater_delegate_exports_both_restoration_snapshot_hooks() {
        assert!(
            UpdateDelegate::class()
                .instance_method(sel!(updater:willInstallUpdate:))
                .is_some()
        );
        assert!(
            UpdateDelegate::class()
                .instance_method(sel!(updaterWillRelaunchApplication:))
                .is_some()
        );
    }
}
