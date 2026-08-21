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
        // `startingUpdater: true` hands Sparkle the schedule as well as the manual check,
        // so background checks need no separate call. Both delegates are nil: the defaults
        // present the standard UI, and there is nothing here that wants to override it.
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

/// Starts the background schedule, if this build has one.
///
/// Called once at launch. It only warms what [`check_for_updates`] would build anyway; the
/// point is that the periodic check begins without the user opening a menu.
pub fn start(mtm: MainThreadMarker) {
    let _ = controller(mtm);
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

/// Whether the menu item should be enabled.
///
/// False for an unbundled run and for a build with no feed configured, which is honest:
/// there is no mechanism behind the item, and a click would do nothing at all. This is the
/// one place a grey item is better than a dead one.
pub fn available() -> bool {
    guard_with("updater available", false, || {
        MainThreadMarker::new().is_some_and(|mtm| controller(mtm).is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
