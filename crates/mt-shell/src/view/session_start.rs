//! Starting a pane's shell: synchronous and background spawn, pending-session adoption,
//! and the restoration surfaces shown while a restored shell starts.

use super::input::{cached_restoration_cwd, resolve_session_cwd};
use super::*;

thread_local! {
    /// Off-main-thread first-session work waiting to be adopted by its view.
    ///
    /// This state exists only between first-frame submission and spawn completion. Keeping
    /// it in the per-view ivars permanently charged every pane for a startup-only handle
    /// and broke the repository's RAM baseline. All access is on AppKit's main thread;
    /// teardown and the completion callback both remove by the stable Objective-C address.
    static PENDING_INITIAL_SESSIONS: RefCell<Vec<PendingInitialSession>> =
        const { RefCell::new(Vec::new()) };
}

pub(super) struct PendingInitialSession {
    key: usize,
    view: Retained<TerminalView>,
    session: mt_gpu::PendingSession,
    tab_open_started: Option<std::time::Instant>,
}

#[cfg(debug_assertions)]
pub(super) static INITIAL_SESSION_ADOPTION_CALLBACKS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(super) fn pending_session_key(view: &TerminalView) -> usize {
    std::ptr::from_ref(view).addr()
}

pub(super) fn replace_pending_session(
    view: &TerminalView,
    session: mt_gpu::PendingSession,
    tab_open_started: Option<std::time::Instant>,
) -> Option<mt_gpu::PendingSession> {
    let key = pending_session_key(view);
    PENDING_INITIAL_SESSIONS.with_borrow_mut(|pending| {
        if let Some(previous) = pending.iter_mut().find(|candidate| candidate.key == key) {
            // AppKit may reuse a freed TerminalView address while an old worker's queued
            // completion is still pending. The numeric key then matches by ABA, but the
            // retained owner does not. Always move ownership to the current view before
            // replacing the session; a stale callback can only observe the new entry and
            // its `is_finished` guard, so it cannot adopt unfinished work.
            previous.view = view.retain();
            previous.tab_open_started = tab_open_started;
            return Some(std::mem::replace(&mut previous.session, session));
        }
        pending.push(PendingInitialSession {
            key,
            view: view.retain(),
            session,
            tab_open_started,
        });
        None
    })
}

pub(super) fn adopt_initial_session_for_key(key: usize) {
    #[cfg(debug_assertions)]
    INITIAL_SESSION_ADOPTION_CALLBACKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let view = PENDING_INITIAL_SESSIONS.with_borrow(|pending| {
        pending
            .iter()
            .find(|candidate| candidate.key == key)
            .map(|candidate| candidate.view.clone())
    });
    if let Some(view) = view {
        guard("initial session completion", || {
            view.on_initial_session_adoption()
        });
    }
}

pub(super) fn pending_session_is_finished(view: &TerminalView) -> bool {
    let key = pending_session_key(view);
    PENDING_INITIAL_SESSIONS.with_borrow(|pending| {
        pending
            .iter()
            .find(|candidate| candidate.key == key)
            .is_some_and(|candidate| candidate.session.is_finished())
    })
}

pub(super) fn has_pending_initial_session(view: &TerminalView) -> bool {
    let key = pending_session_key(view);
    PENDING_INITIAL_SESSIONS
        .with_borrow(|pending| pending.iter().any(|candidate| candidate.key == key))
}

/// Forgets `view`'s unadopted session. Its eventual `Session` ends off the main thread;
/// see [`mt_gpu::PendingSession::discard`] for the stall this avoids.
pub(super) fn discard_pending_session(view: &TerminalView) -> bool {
    take_pending_session(view)
        .map(|pending| pending.session.discard())
        .is_some()
}

pub(super) fn take_pending_session(view: &TerminalView) -> Option<PendingInitialSession> {
    let key = pending_session_key(view);
    PENDING_INITIAL_SESSIONS.with_borrow_mut(|pending| {
        let index = pending.iter().position(|candidate| candidate.key == key)?;
        Some(pending.swap_remove(index))
    })
}

impl TerminalView {
    /// Starts the animation clock, so the epoch is the first visible frame rather than
    /// process start.
    pub fn start_clock(&self) {
        self.start_clock_in(None);
    }

    /// Establishes real drawable geometry, then dispatches the first shell.
    pub(crate) fn spawn_initial_session_async(&self) -> mt_gpu::PendingSession {
        if !self.ivars().sized.get() {
            self.resize_drawable();
        }
        if let Some(cwd) = self
            .ivars()
            .renderer
            .borrow()
            .session_start_inheritance_hint(None)
        {
            seed_restoration_cwd_cache(self, &cwd.to_string_lossy());
        }
        let tab_url =
            crate::window_background::tab_id_for_view(self).map(crate::tab_model::TabId::deep_link);
        tab_url.as_deref().map_or_else(
            || self.ivars().renderer.borrow().spawn_initial_session_async(),
            |tab_url| {
                self.ivars()
                    .renderer
                    .borrow()
                    .spawn_initial_session_async_in_with_tab_url(None, tab_url)
            },
        )
    }

    /// As [`Self::spawn_initial_session_async`], inheriting the opening pane's directory.
    pub(crate) fn spawn_initial_session_async_in(
        &self,
        cwd: Option<&std::path::Path>,
    ) -> mt_gpu::PendingSession {
        if !self.ivars().sized.get() {
            self.resize_drawable();
        }
        if let Some(cwd) = self
            .ivars()
            .renderer
            .borrow()
            .session_start_inheritance_hint(cwd)
        {
            seed_restoration_cwd_cache(self, &cwd.to_string_lossy());
        }
        let tab_url =
            crate::window_background::tab_id_for_view(self).map(crate::tab_model::TabId::deep_link);
        tab_url.as_deref().map_or_else(
            || {
                self.ivars()
                    .renderer
                    .borrow()
                    .spawn_initial_session_async_in(cwd)
            },
            |tab_url| {
                self.ivars()
                    .renderer
                    .borrow()
                    .spawn_initial_session_async_in_with_tab_url(cwd, tab_url)
            },
        )
    }

    /// As [`Self::spawn_initial_session_async`], preserving an exact external directory.
    pub(crate) fn spawn_initial_session_async_at(
        &self,
        cwd: &std::path::Path,
    ) -> mt_gpu::PendingSession {
        if !self.ivars().sized.get() {
            self.resize_drawable();
        }
        seed_restoration_cwd_cache(self, &cwd.to_string_lossy());
        let tab_url =
            crate::window_background::tab_id_for_view(self).map(crate::tab_model::TabId::deep_link);
        tab_url.as_deref().map_or_else(
            || {
                self.ivars()
                    .renderer
                    .borrow()
                    .spawn_initial_session_async_at(cwd)
            },
            |tab_url| {
                self.ivars()
                    .renderer
                    .borrow()
                    .spawn_initial_session_async_at_with_tab_url(cwd, tab_url)
            },
        )
    }

    /// Adopts a ready first shell or schedules its completion without blocking AppKit.
    pub(crate) fn start_clock_with_pending_session(&self, pending: mt_gpu::PendingSession) -> bool {
        self.start_clock_with_pending_session_from(pending, None)
    }

    /// The new-tab form retains the request timestamp only until the worker is adopted,
    /// keeping diagnostics out of every live pane's permanent ivars.
    pub(crate) fn start_clock_with_pending_session_from(
        &self,
        mut pending: mt_gpu::PendingSession,
        tab_open_started: Option<std::time::Instant>,
    ) -> bool {
        self.prepare_session_start();
        // The tab path overlaps spawn with the custom selection/layout work. Most shells
        // are ready by the time its first frame is committed; avoid allocating a registry
        // entry and scheduling a redundant run-loop wake in that hot case.
        if pending.is_finished() {
            if discard_pending_session(self) {
                eprintln!("mt-shell: replaced an unfinished initial session");
            }
            self.finish_pending_initial_session(pending, tab_open_started);
            return true;
        }
        let key = pending_session_key(self);
        pending.on_ready_main(move || adopt_initial_session_for_key(key));
        if let Some(replaced) = replace_pending_session(self, pending, tab_open_started) {
            replaced.discard();
            eprintln!("mt-shell: replaced an unfinished initial session");
        }
        // Completion may have raced registration. Adopt without waiting for the queued
        // callback; that callback will find no registry entry and become a cheap no-op.
        if pending_session_is_finished(self) {
            self.on_initial_session_adoption();
            return true;
        }
        false
    }

    pub(super) fn on_initial_session_adoption(&self) {
        // The pending registry retains its view until completion. If the window closed
        // during filesystem preparation, detach the worker; its eventual Session result
        // is then dropped on that worker and closes its child without touching this view.
        if self.window().is_none() {
            discard_pending_session(self);
            return;
        }
        if !pending_session_is_finished(self) {
            // Completion owns the next wake-up. Polling every millisecond made a quiet
            // run loop wait until its next display turn and spent timers while it waited.
            return;
        }
        let Some(pending) = take_pending_session(self) else {
            return;
        };
        self.finish_pending_initial_session(pending.session, pending.tab_open_started);
    }

    pub(super) fn finish_pending_initial_session(
        &self,
        session: mt_gpu::PendingSession,
        tab_open_started: Option<std::time::Instant>,
    ) {
        let failed = {
            let mut renderer = self.ivars().renderer.borrow_mut();
            renderer.finish_initial_session(session);
            renderer.startup_error.is_some()
        };
        if failed {
            let _ = crate::window_background::update_tab_title(self, "Shell failed to start");
        }
        crate::app::startup_mark("PTY session attached");
        if let Some(started) = tab_open_started {
            eprintln!(
                "mt-tab-open: {:>8.3} ms PTY session attached asynchronously",
                started.elapsed().as_secs_f64() * 1_000.0
            );
        }
        self.start_model_pump();
    }

    /// As [`Self::start_clock`], with the directory the new shell should start in.
    ///
    /// The caller passes the *splitting* pane's `cwd`, which OSC 7 keeps current. `None`
    /// falls back to `$HOME` — see [`mt_gpu::Renderer::start_session_in`].
    pub fn start_clock_in(&self, cwd: Option<&std::path::Path>) {
        self.prepare_session_start();
        if let Some(cwd) = self
            .ivars()
            .renderer
            .borrow()
            .session_start_inheritance_hint(cwd)
        {
            seed_restoration_cwd_cache(self, &cwd.to_string_lossy());
        }
        let tab_url =
            crate::window_background::tab_id_for_view(self).map(crate::tab_model::TabId::deep_link);
        if let Some(tab_url) = tab_url.as_deref() {
            self.ivars()
                .renderer
                .borrow_mut()
                .start_session_in_with_tab_url(cwd, tab_url);
        } else {
            self.ivars().renderer.borrow_mut().start_session_in(cwd);
        }
        self.start_model_pump();
    }

    pub(super) fn prepare_session_start(&self) {
        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        renderer.start_clock(now);
        renderer.motion_enabled = !reduce_motion();
        renderer.pacer.note_activity(now);
    }

    /// As [`Self::start_clock_in`], but the directory is an explicit external target.
    ///
    /// Finder Services promise “Here”, so the renderer must not reinterpret this path
    /// through the `shell.working_directory` policy used by ordinary new tabs.
    pub fn start_clock_at(&self, cwd: &std::path::Path) {
        self.prepare_session_start();
        seed_restoration_cwd_cache(self, &cwd.to_string_lossy());
        let tab_url =
            crate::window_background::tab_id_for_view(self).map(crate::tab_model::TabId::deep_link);
        if let Some(tab_url) = tab_url.as_deref() {
            self.ivars()
                .renderer
                .borrow_mut()
                .start_session_at_with_tab_url(cwd, tab_url);
        } else {
            self.ivars().renderer.borrow_mut().start_session_at(cwd);
        }
        self.start_model_pump();
    }

    /// Where this pane's shell currently is, for a new pane to inherit.
    pub fn session_cwd(&self) -> Option<String> {
        let renderer = self.ivars().renderer.borrow();
        let local = renderer.session_cwd();
        let remote = renderer.has_remote_session_cwd();
        resolve_session_cwd(local, remote, || {
            cached_restoration_cwd(self.text_input_owner())
        })
    }

    pub(crate) fn startup_close_should_settle(&self) -> bool {
        let renderer = self.ivars().renderer.borrow();
        renderer.startup_close_should_settle()
            && (renderer.startup_session_attached() || has_pending_initial_session(self))
    }

    pub(crate) fn startup_input_uncommitted(&self) -> bool {
        self.ivars().renderer.borrow().startup_input_uncommitted()
    }

    /// Captures the visible grid only when AppKit is already encoding an opted-in
    /// restoration archive. No copy is retained by an ordinary live pane.
    pub(crate) fn restoration_surface(
        &self,
        max_bytes: usize,
    ) -> Option<mt_core::RestorationSurface> {
        self.ivars()
            .renderer
            .borrow()
            .capture_restoration_surface(max_bytes)
    }

    /// Installs a cold visual surface before the replacement shell starts.
    pub(crate) fn install_restoration_surface(&self, surface: mt_core::RestorationSurface) {
        self.ivars()
            .renderer
            .borrow_mut()
            .install_restoration_surface(surface);
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn has_pending_initial_session_for_probe(&self) -> bool {
        has_pending_initial_session(self)
    }

    /// Counts main-run-loop delivery of asynchronous initial-session completion callbacks.
    /// Tests use the delta to distinguish a dropped late result from a callback that never
    /// ran; release builds contain neither the counter nor this accessor.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn initial_session_adoption_callbacks_for_probe() -> u64 {
        INITIAL_SESSION_ADOPTION_CALLBACKS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Counts bounded watchdog callbacks while the first PTY worker is pending.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn pending_retirement_pump_callbacks_for_probe(&self) -> u64 {
        self.ivars().pending_retirement_pump_callbacks.get()
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn install_restoration_surface_for_probe(&self, surface: mt_core::RestorationSurface) {
        self.install_restoration_surface(surface);
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn restoration_surface_active_for_probe(&self) -> bool {
        self.ivars()
            .renderer
            .borrow()
            .restoration_surface_active_for_probe()
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn restoration_surface_text_for_probe(&self) -> String {
        use mt_core::GridSource;

        let surface = self
            .ivars()
            .renderer
            .borrow()
            .capture_restoration_surface(192 * 1024);
        let Some(surface) = surface else {
            return String::new();
        };
        let mut text = String::new();
        for row in 0..surface.rows() {
            for col in 0..surface.cols() {
                text.push(surface.cell(col, row).map_or(' ', |cell| cell.ch));
            }
            text.push('\n');
        }
        text
    }

    /// Installs a real Session with a deterministic first PTY batch. Debug-only: the
    /// shipped app has no synthetic-output entry point.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn install_session_output_for_restoration_probe(&self, bytes: &[u8]) -> bool {
        self.ivars()
            .renderer
            .borrow_mut()
            .install_session_output_for_probe(bytes)
    }

    /// Queues another real parser batch for a restoration integration probe.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn enqueue_session_output_for_restoration_probe(&self, bytes: &[u8]) -> bool {
        self.ivars()
            .renderer
            .borrow()
            .enqueue_session_output_for_probe(bytes)
    }

    /// Executes the shipped model-pump body once. `on_model_pump` schedules its normal
    /// successor; clearing the latch makes that delayed call terminate without chaining.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn pump_session_once_for_restoration_probe(&self) {
        self.ivars().model_pump_started.set(true);
        self.on_model_pump();
        self.ivars().model_pump_started.set(false);
    }

    /// Reaps the inert probe child before a short-lived integration process can exit.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn shutdown_session_for_restoration_probe(&self) {
        self.ivars()
            .renderer
            .borrow_mut()
            .shutdown_session_for_probe();
    }
}
