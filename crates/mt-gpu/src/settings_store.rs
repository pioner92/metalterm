//! The one `Settings` in the process.
//!
//! `SETTINGS.md` §1 makes this a property of the application, not of a session: two tabs
//! and the settings window all read and write the same object. Before this, every
//! [`Renderer`](crate::Renderer) loaded its own copy and the one-second `mtime` poll was
//! the only thing bringing them back together — which made two tabs agree on a delay, and
//! only if the change round-tripped through the file.
//!
//! Thread-local rather than global for the same reason as [`GpuContext`](crate::context):
//! everything that touches it is main-thread-only by construction.

use std::cell::RefCell;
use std::rc::Rc;

use mt_core::settings::Settings;

pub type SharedSettings = Rc<RefCell<Settings>>;

thread_local! {
    static STORE: RefCell<Option<SharedSettings>> = const { RefCell::new(None) };
}

/// The process's settings, read from disk on first use.
#[must_use]
pub fn shared() -> SharedSettings {
    STORE.with_borrow_mut(|slot| {
        Rc::clone(slot.get_or_insert_with(|| Rc::new(RefCell::new(Settings::load()))))
    })
}

/// Points the store at a fresh `Settings`. Tests only: they redirect `XDG_CONFIG_HOME`
/// per test, and a lazily-loaded store would otherwise hand the second test the first
/// test's file.
pub fn replace_for_tests(settings: Settings) {
    STORE.with_borrow_mut(|slot| *slot = Some(Rc::new(RefCell::new(settings))));
}
