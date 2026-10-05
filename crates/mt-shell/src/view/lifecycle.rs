use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DrawableResidencyAction {
    KeepResident,
    Suspend,
    StaySuspended,
    Restore,
}

const SUSPENDED_RETIREMENT_UPDATES: u8 = MAX_DRAWABLE_COUNT as u8;
const SUSPENDED_RETIREMENT_TIMEOUT_SECONDS: f64 = 0.25;

/// Dead-source rebuilds one tab activation may attempt before giving up on its verifier.
///
/// Each rebuild is a 50 ms one-shot. Without a bound, a restored layer that never yields a
/// surface while its window reports itself visible turned the verifier into an endless
/// 20 Hz invalidate/flush/recreate loop; six attempts cover a full 300 ms of Core
/// Animation commits, after which the ordinary pacer and the next activation take over.
pub(super) const ACTIVATION_VERIFIER_REBUILD_LIMIT: u8 = 6;

pub(super) const fn activation_verifier_may_rearm(rebuilds: u8) -> bool {
    rebuilds < ACTIVATION_VERIFIER_REBUILD_LIMIT
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SuspendedDrawableRetirement {
    pub(super) generation: u64,
    pub(super) source_generation: u64,
    pub(super) remaining: u8,
    pub(super) submitted: u8,
    pub(super) deadline: f64,
}

impl SuspendedDrawableRetirement {
    pub(super) const fn new() -> Self {
        Self {
            generation: 0,
            source_generation: 0,
            remaining: 0,
            submitted: 0,
            deadline: 0.0,
        }
    }

    fn next_generation(self) -> u64 {
        self.generation.wrapping_add(1).max(1)
    }

    pub(super) fn active(self) -> bool {
        self.source_generation != 0
    }

    pub(super) fn arm(self, source_generation: u64, now: f64) -> Self {
        debug_assert_ne!(source_generation, 0);
        Self {
            generation: self.next_generation(),
            source_generation,
            remaining: SUSPENDED_RETIREMENT_UPDATES,
            submitted: 0,
            deadline: now + SUSPENDED_RETIREMENT_TIMEOUT_SECONDS,
        }
    }

    /// Moves an in-progress retirement to a replacement display source while preserving
    /// the global three-attempt bound. Bumping the operation generation makes completion
    /// of any re-entrant work begun by the predecessor harmless.
    pub(super) fn retarget(self, source_generation: u64) -> Self {
        if !self.active() {
            return self;
        }
        Self {
            generation: self.next_generation(),
            source_generation,
            ..self
        }
    }

    /// Invalidates every token issued by this operation. Keep `submitted` as the final
    /// observable result for debug integration tests; the next arm resets it.
    pub(super) fn cancel(self) -> Self {
        Self {
            generation: self.next_generation(),
            source_generation: 0,
            remaining: 0,
            deadline: 0.0,
            ..self
        }
    }

    pub(super) fn begin_update(self, source_generation: u64) -> (Self, RetirementUpdate) {
        if !self.active() || self.remaining == 0 {
            return (self, RetirementUpdate::Inactive);
        }
        if source_generation != self.source_generation {
            return (self, RetirementUpdate::StaleSource);
        }
        (
            Self {
                remaining: self.remaining - 1,
                ..self
            },
            RetirementUpdate::Attempt {
                generation: self.generation,
            },
        )
    }

    /// Classifies the delegate callback before it can reach ordinary rendering. Source
    /// identity comes first: a 1x1 update queued before restore or rebind must be dropped,
    /// even though the pane is full-size and renderable by the time it is delivered.
    pub(super) fn route_update(
        self,
        source_is_current: bool,
        drawable_suspended: bool,
        source_generation: u64,
    ) -> (Self, RetirementUpdate) {
        if !source_is_current {
            return (self, RetirementUpdate::StaleSource);
        }
        if !drawable_suspended {
            return (self, RetirementUpdate::Frame);
        }
        self.begin_update(source_generation)
    }

    pub(super) fn finish_update(self, generation: u64, submitted: bool) -> (Self, bool) {
        if generation != self.generation {
            return (self, false);
        }
        let next = Self {
            submitted: self.submitted.saturating_add(u8::from(submitted)),
            ..self
        };
        if submitted && next.remaining != 0 {
            (next, false)
        } else {
            // Failure is fail-stop; success stops after exactly the third attempt.
            (
                Self {
                    source_generation: 0,
                    remaining: 0,
                    deadline: 0.0,
                    ..next
                },
                true,
            )
        }
    }

    pub(super) fn expired(self, now: f64) -> bool {
        self.active() && now >= self.deadline
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RetirementUpdate {
    Frame,
    Inactive,
    StaleSource,
    Attempt { generation: u64 },
}

/// Decides the custom-tab drawable transition without touching AppKit.
///
/// In particular, a selected tab whose layout is temporarily empty must remain
/// suspended. Clearing that state before a full-size drawable exists lets its display
/// link start acquiring the old 1x1 surface, and a later resize has no transition left
/// to repair.
pub(super) fn drawable_residency_action(
    unselected: bool,
    suspended: bool,
    drawable_valid: bool,
) -> DrawableResidencyAction {
    if unselected {
        if suspended {
            DrawableResidencyAction::StaySuspended
        } else {
            DrawableResidencyAction::Suspend
        }
    } else if !suspended {
        DrawableResidencyAction::KeepResident
    } else if drawable_valid {
        DrawableResidencyAction::Restore
    } else {
        DrawableResidencyAction::StaySuspended
    }
}

impl TerminalView {
    /// Submits the first drawable immediately after the window is visible.
    ///
    /// The layer is already sized and no periodic frame can compete for a drawable yet,
    /// so waiting for the first display-link callback would add run-loop/display
    /// turns without changing the frame. Steady state still belongs exclusively to the
    /// display link started immediately after this returns.
    pub(crate) fn present_initial_frame(&self) -> bool {
        self.present_initial_frame_with(mt_gpu::Present::OnCommandBuffer)
    }

    /// Submits a new tab's first themed frame into the caller's Core Animation
    /// transaction. This is used only by the one-shot tab handoff; steady-state frames
    /// continue to present directly from their command buffers.
    pub(crate) fn present_initial_frame_transactional(&self) -> bool {
        self.present_initial_frame_with(mt_gpu::Present::Deferred)
    }

    #[must_use]
    pub(crate) fn has_submitted_frame(&self) -> bool {
        self.ivars().submitted.get() > 0
    }

    fn present_initial_frame_with(&self, present: mt_gpu::Present) -> bool {
        if !self.ivars().sized.get() {
            self.resize_drawable();
        }
        let iv = self.ivars();
        if iv.link.borrow().is_some() || !iv.sized.get() || iv.drawable_suspended.get() {
            crate::app::startup_mark("initial frame unavailable before display link");
            return false;
        }
        let now = current_time();
        let mut renderer = iv.renderer.borrow_mut();
        // `Renderer::new` has an epoch of zero. Comparing the host's absolute display
        // time with it can put the very first caret straight into the off half of its
        // blink cycle. Establish the visible epoch before preparing this manual frame;
        // the normal session-start path may reset it a moment later without moving it.
        renderer.start_clock(now);
        renderer.motion_enabled = !reduce_motion();
        renderer.pacer.note_activity(now);
        // Do not consume PTY output here. A shell may open synchronized-output mode in
        // its first write; polling it before this blank/theme frame would correctly hold
        // presentation until the block closes, recreating the display-link wait this
        // one-shot is meant to avoid. The normal model/display pumps consume that output
        // immediately afterwards and retain the synchronization guarantee for content.
        // `makeKeyAndOrderFront` has completed, while AppKit's occlusion notification is
        // not delivered until the next turn. The window is presentable now; keeping the
        // stale pre-ordering bit would make the pacer reject this one frame.
        renderer.pacer.set_occluded(false);
        renderer.pacer.wake_once(now);
        let Some(cpu_start) = renderer.prepare_frame(now, 0.0) else {
            crate::app::startup_mark("initial frame deferred by renderer");
            return false;
        };
        let layer = iv.layer.borrow().clone();
        let Some(drawable) = layer.nextDrawable() else {
            crate::app::startup_mark("initial drawable unavailable");
            return false;
        };
        renderer.encode_frame(now, cpu_start, &drawable, present);
        iv.submitted.set(iv.submitted.get() + 1);
        drop(renderer);
        crate::app::startup_mark_first_frame();
        true
    }

    /// Gives a discrete split-layout transaction temporary ownership of drawable
    /// acquisition. Returns whether a running link has to be restored afterwards.
    pub(super) fn suspend_display_link_for_split_resize(&self) -> bool {
        if self.ivars().link.borrow().is_none() {
            return false;
        }
        self.invalidate_display_link();
        true
    }

    /// Couples the next drawable presentation to the Core Animation transaction that
    /// changes this pane's bounds. This affects presentation only: the renderer keeps its
    /// ordinary discrete-resize reflow settle. The asynchronous path remains steady state.
    pub(super) fn set_split_resize_transactional(&self, transactional: bool) {
        self.ivars()
            .layer
            .borrow()
            .setPresentsWithTransaction(transactional);
    }

    pub(crate) fn set_tab_handoff_transactional(&self, transactional: bool) {
        self.ivars()
            .layer
            .borrow()
            .setPresentsWithTransaction(transactional);
    }

    /// Presents one already-resized frame while the display link is suspended.
    /// `Present::Deferred` waits only until the GPU schedules the command buffer, not
    /// until it finishes executing.
    pub(super) fn present_split_resize_frame(&self) -> bool {
        let iv = self.ivars();
        if iv.link.borrow().is_some() || !iv.sized.get() || iv.drawable_suspended.get() {
            return false;
        }
        let now = current_time();
        let mut renderer = iv.renderer.borrow_mut();
        renderer.poll_session(now);
        self.encode_deferred_resize_frame(&mut renderer, now)
    }

    /// Publishes the first full-size frame of a restored custom tab before its periodic
    /// display source resumes. The selected wrapper has already forced its deferred
    /// subtree layout, so this drawable matches the final visible bounds.
    pub(super) fn present_custom_tab_restore_frame(&self) -> bool {
        let iv = self.ivars();
        if iv.link.borrow().is_some() || !iv.sized.get() || iv.drawable_suspended.get() {
            return false;
        }
        // Restoring drawableSize and forcing subtree layout update AppKit state immediately
        // but can still leave drawable availability queued behind the view's display pass.
        // Complete that pass before asking the stable CAMetalLayer for its first restored
        // surface, otherwise a rapid close cascade exposes one background-only frame.
        self.setNeedsDisplay(true);
        self.displayIfNeeded();
        CATransaction::flush();
        let now = current_time();
        let mut renderer = iv.renderer.borrow_mut();
        renderer.poll_session(now);
        renderer.invalidate_presentation_surface();
        renderer.pacer.wake_once(now);
        let submitted = self.encode_deferred_resize_frame(&mut renderer, now);
        #[cfg(debug_assertions)]
        super::restore_probe::record(
            iv.pane_sequence,
            submitted,
            iv.layer.borrow().presentsWithTransaction(),
        );
        submitted
    }

    /// Restores the ordinary one-frame-latency display path after a split transaction.
    pub(super) fn resume_display_link_after_split_resize(&self, was_running: bool) {
        if was_running {
            self.start_display_link();
        }
    }

    fn encode_deferred_resize_frame(&self, renderer: &mut Renderer, now: f64) -> bool {
        let iv = self.ivars();
        let Some(cpu_start) = renderer.prepare_frame(now, 0.0) else {
            return false;
        };
        let layer = iv.layer.borrow().clone();
        let Some(drawable) = layer.nextDrawable() else {
            // `prepare_frame` consumed the one owed presentation before Core Animation
            // told us that the restored layer has no surface yet. Return that debt to
            // the pacer: otherwise the display link can tick forever while every later
            // callback is rejected as idle, leaving only the layer background visible.
            renderer.pacer.wake_once(now);
            return false;
        };
        renderer.encode_frame(now, cpu_start, &drawable, mt_gpu::Present::Deferred);
        iv.submitted.set(iv.submitted.get() + 1);
        true
    }

    pub fn new(mtm: MainThreadMarker, frame: NSRect, renderer: Renderer) -> Retained<Self> {
        let layer = CAMetalLayer::new();
        let drawable_device = renderer.gpu().device.clone();
        configure_layer(&layer, &drawable_device);
        let this = Self::alloc(mtm).set_ivars(Ivars {
            layer: RefCell::new(layer),
            renderer: RefCell::new(renderer),
            pane_sequence: NEXT_PANE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            last_timestamp: Cell::new(0.0),
            sized: Cell::new(false),
            drawable_suspended: Cell::new(false),
            drawable_retirement: Cell::new(SuspendedDrawableRetirement::new()),
            display_link_generation: Cell::new(0),
            #[cfg(debug_assertions)]
            retirement_total_attempts: Cell::new(0),
            #[cfg(debug_assertions)]
            pending_retirement_pump_callbacks: Cell::new(0),
            runtime_torn_down: Cell::new(false),
            layer_bg: Cell::new(None),
            link: RefCell::new(None),
            display_link_display: Cell::new(0),
            display_link_resume_armed: Cell::new(false),
            display_link_verify_armed: Cell::new(false),
            display_link_verify_on_visibility: Cell::new(false),
            display_link_verify_ticks: Cell::new(0),
            display_link_verify_rebuilds: Cell::new(0),
            #[cfg(debug_assertions)]
            display_link_rebinds: Cell::new(0),
            #[cfg(debug_assertions)]
            display_link_verifications: Cell::new(0),
            #[cfg(debug_assertions)]
            screen_change_notifications: Cell::new(0),
            #[cfg(debug_assertions)]
            screen_wake_notifications: Cell::new(0),
            #[cfg(debug_assertions)]
            window_key_override: Cell::new(None),
            #[cfg(debug_assertions)]
            window_visible_override: Cell::new(None),
            #[cfg(debug_assertions)]
            window_display_override: Cell::new(None),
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
            input_poll_armed: Cell::new(false),
            input_poll_attempts: Cell::new(0),
            latency_autorun_armed: Cell::new(false),
            exit_close_scheduled: Cell::new(false),
            kept_for_failed_start: Cell::new(false),
            // Unknown until the first settings adoption. Positive infinity keeps the
            // pre-window `isOpaque` answer on the shipped fast path while still making
            // the first sync configure CAMetalLayer when the 1.0 default is selected.
            window_opacity: Cell::new(f64::INFINITY),
            window_appearance: Cell::new(None),
            selection_origin: Cell::new(None),
            prompt_click: Cell::new(None),
            release_owed: RefCell::new(ReleaseOwed::default()),
            selection_dragging: Cell::new(false),
            rail_dragging: Cell::new(None),
            autoscroll_from: Cell::new(None),
            scroll_carry: Cell::new(0.0),
            scroll_carry_owner: Cell::new(0),
            mouse_moved_enabled: Cell::new(None),
            text_cursor_policy: Cell::new(None),
            last_refresh: Cell::new(0.0),
            observed_layout_window: RefCell::new(None),
            system_top_inset: Cell::new(0.0),
            marked_text: RefCell::new(String::new()),
            marked_selection: Cell::new(NSRange::new(NSNotFound as usize, 0)),
            // Preserve the historical terminal-Alt behaviour until the first policy
            // sync immediately below resolves the actual input source and settings.
            left_option_mode: Cell::new(EffectiveOptionMode::LegacyUs),
            right_option_mode: Cell::new(EffectiveOptionMode::LegacyUs),
            ascii_shortcut_layout: Cell::new(true),
            last_title: RefCell::new(None),
            published_tab_activity_revision: Cell::new(u64::MAX),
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

    /// `(scroll rebuilds, lift in flight, submitted, ticks)` for the e2e lift scenario.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn lift_probe_for_test(&self) -> (u32, bool, u64, u64) {
        let (submitted, ticks) = self.frame_counts();
        let renderer = self.ivars().renderer.borrow();
        (
            renderer.scroll_rebuilds(),
            renderer.feed_lift_active_for_probe(),
            submitted,
            ticks,
        )
    }

    /// Makes an offscreen AppKit fixture eligible to render. Production derives these
    /// two flags from window notifications; lifecycle tests deliberately keep their
    /// windows away from the user's active app and therefore need an explicit witness.
    #[doc(hidden)]
    pub fn force_active_for_test(&self) {
        let mut renderer = self.ivars().renderer.borrow_mut();
        renderer.pacer.set_occluded(false);
        renderer.pacer.set_key(true);
    }

    /// Makes an offscreen fixture publish terminal focus without activating its process.
    /// Production builds have no override storage or branch.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn force_window_key_for_test(&self) {
        self.ivars().window_key_override.set(Some(true));
    }

    /// Identifies the current presentation clock and its observer deliveries.
    #[doc(hidden)]
    pub fn display_link_lifecycle_for_test(&self) -> (Option<usize>, u64, u64, u64) {
        let iv = self.ivars();
        let identity = iv
            .link
            .borrow()
            .as_ref()
            .map(|link| Retained::as_ptr(link) as usize);
        #[cfg(debug_assertions)]
        {
            (
                identity,
                iv.display_link_rebinds.get(),
                iv.screen_change_notifications.get(),
                iv.screen_wake_notifications.get(),
            )
        }
        #[cfg(not(debug_assertions))]
        {
            (identity, 0, 0, 0)
        }
    }

    /// Reports whether the current presentation clock is paused.
    #[doc(hidden)]
    pub fn display_link_paused_for_test(&self) -> Option<bool> {
        self.ivars()
            .link
            .borrow()
            .as_ref()
            .map(|link| link.isPaused())
    }

    /// Sets the current source's pause bit so rebind tests can prove that clock
    /// replacement preserves presentation ownership.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn set_display_link_paused_for_test(&self, paused: bool) {
        self.set_display_link_paused(paused);
    }

    /// Reports whether this pane currently owns a presentation source.
    #[doc(hidden)]
    pub fn display_link_resident_for_test(&self) -> bool {
        self.ivars().link.borrow().is_some()
    }

    /// Reports bounded hidden-drawable retirement state as
    /// `(active, remaining, submitted, total_attempts, generation)`.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn drawable_retirement_for_test(&self) -> (bool, u8, u8, u64, u64) {
        let iv = self.ivars();
        let state = iv.drawable_retirement.get();
        (
            state.active(),
            state.remaining,
            state.submitted,
            iv.retirement_total_attempts.get(),
            state.generation,
        )
    }

    /// Forces the same fail-stop deadline branch used by the model pump.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn expire_drawable_retirement_for_test(&self) {
        let iv = self.ivars();
        let state = iv.drawable_retirement.get();
        if state.active() {
            iv.drawable_retirement.set(SuspendedDrawableRetirement {
                deadline: 0.0,
                ..state
            });
        }
        self.cancel_expired_suspended_retirement();
    }

    /// Reports whether the next-run-loop activation restart is queued.
    #[doc(hidden)]
    pub fn display_link_resume_armed_for_test(&self) -> bool {
        self.ivars().display_link_resume_armed.get()
    }

    /// Reports whether the delayed liveness verifier owns a pending callback.
    #[doc(hidden)]
    pub fn display_link_verify_armed_for_test(&self) -> bool {
        self.ivars().display_link_verify_armed.get()
    }

    /// Reports whether occlusion postponed one liveness check until the window is shown.
    #[doc(hidden)]
    pub fn display_link_verify_waiting_for_visibility_for_test(&self) -> bool {
        self.ivars().display_link_verify_on_visibility.get()
    }

    /// Counts one-shot verifier selectors actually scheduled by the production path.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn display_link_verifications_for_test(&self) -> u64 {
        self.ivars().display_link_verifications.get()
    }

    #[doc(hidden)]
    pub fn sync_window_state_for_test(&self) {
        self.sync_window_state();
    }

    /// Overrides AppKit occlusion only for deterministic offscreen lifecycle tests.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn set_window_visible_for_test(&self, visible: bool) {
        self.ivars().window_visible_override.set(Some(visible));
    }

    /// Overrides `NSScreenNumber` so lifecycle tests can model a pane moving between two
    /// displays without requiring a particular monitor arrangement on the test host.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn set_window_display_id_for_test(&self, display: u32) {
        self.ivars().window_display_override.set(Some(display));
    }

    /// Runs the same display-identity reconciliation as `viewDidMoveToWindow`.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn reconcile_window_display_for_test(&self) {
        self.rebind_display_link_if_display_changed();
    }

    /// Reports whether AppKit currently attaches this pane's full presentation layer.
    #[doc(hidden)]
    pub fn drawable_layer_attached_for_test(&self) -> bool {
        !self.ivars().drawable_suspended.get() && self.wantsLayer() && self.layer().is_some()
    }

    /// Reports whether the NSView remains layer-backed while its drawable is dormant.
    #[doc(hidden)]
    pub fn dormant_backing_layer_attached_for_test(&self) -> bool {
        self.ivars().drawable_suspended.get() && self.wantsLayer() && self.layer().is_some()
    }

    /// Identity of the CAMetalLayer retained by this pane.
    #[doc(hidden)]
    pub fn drawable_layer_identity_for_test(&self) -> usize {
        Retained::as_ptr(&self.ivars().layer.borrow()) as usize
    }

    /// Geometry of the currently retained presentation layer in view points.
    #[doc(hidden)]
    pub fn drawable_layer_frame_for_test(&self) -> [f64; 4] {
        let frame = self.ivars().layer.borrow().frame();
        [
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
        ]
    }

    /// Reports the compositing contract carried by the current CAMetalLayer.
    #[doc(hidden)]
    pub fn drawable_layer_opaque_for_test(&self) -> bool {
        self.ivars().layer.borrow().isOpaque()
    }

    /// Reports the current layer background alpha without materializing a drawable.
    #[doc(hidden)]
    pub fn drawable_layer_background_alpha_for_test(&self) -> Option<f64> {
        self.ivars()
            .layer
            .borrow()
            .backgroundColor()
            .map(|color| CGColor::alpha(Some(&color)))
    }

    /// Reports whether Core Animation still exposes the layer-managed presented surface.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn drawable_layer_has_contents_for_test(&self) -> bool {
        // SAFETY: this read-only probe retains the optional Objective-C contents object
        // for the duration of the call; the layer is main-thread confined with the view.
        unsafe { self.ivars().layer.borrow().contents().is_some() }
    }

    /// Makes a newly constructed pane eligible for custom-tab drawable suspension.
    ///
    /// This runs before the pane joins a window. Marking it suspended is essential: its
    /// first AppKit layout must restore its own layer instead of treating its
    /// never-presented constructor surface as already resident.
    pub(crate) fn prepare_for_custom_tab_attachment(&self) {
        let iv = self.ivars();
        if iv.drawable_suspended.replace(true) {
            return;
        }
        self.invalidate_display_link();
        iv.renderer.borrow_mut().release_in_flight_frames();
        iv.layer.borrow().setDrawableSize(NSSize::new(1.0, 1.0));
        iv.layer_bg.set(None);
    }

    /// Re-runs the shipped registration path to prove selector observers do not stack.
    #[doc(hidden)]
    pub fn refresh_window_observers_for_test(&self) {
        self.observe_window();
    }

    /// Exposes the display-clock boundary used to classify long frame intervals.
    #[doc(hidden)]
    pub fn display_timestamp_for_test(&self) -> f64 {
        self.ivars().last_timestamp.get()
    }

    /// Plants a stale display-clock boundary to model time spent with every screen asleep.
    #[doc(hidden)]
    pub fn set_display_timestamp_for_test(&self, timestamp: f64) {
        self.ivars().last_timestamp.set(timestamp);
    }

    /// Captures the view, layer, renderer and PTY geometry without retaining a borrow.
    pub fn resize_snapshot(&self) -> ResizeSnapshot {
        let iv = self.ivars();
        let bounds = self.bounds().size;
        let drawable = iv.layer.borrow().drawableSize();
        let renderer = iv.renderer.borrow();
        let state = renderer.resize_state();
        let (scroll_position, content_origin_pixels, anchor_blank_pixels) =
            renderer.scroll_probe_for_test();
        let feed_clip = renderer.layout().feed_clip_band();
        let (submitted_frames, display_ticks) = self.frame_counts();
        ResizeSnapshot {
            bounds_points: [bounds.width, bounds.height],
            backing_scale: self
                .window()
                .map_or(2.0, |window| window.backingScaleFactor()),
            drawable_pixels: [drawable.width, drawable.height],
            viewport_pixels: renderer.layout().viewport,
            chrome_top_pixels: renderer.layout().chrome_top,
            header_controls_visible: renderer.header_controls_visible(),
            reflow_settling: renderer.reflow_settling(),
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

    #[cfg(feature = "agent-bridge")]
    pub(crate) fn agent_id(&self) -> u64 {
        self.ivars().pane_sequence
    }

    #[cfg(feature = "agent-bridge")]
    pub(crate) fn agent_buffer_text(
        &self,
        full_buffer: bool,
        max_bytes: usize,
    ) -> (u64, u64, String, bool) {
        self.ivars()
            .renderer
            .borrow()
            .buffer_text_for_agent(full_buffer, max_bytes)
    }

    #[cfg(feature = "agent-bridge")]
    pub(crate) fn agent_shell_ready(&self) -> bool {
        self.ivars().renderer.borrow().prompt_ready_for_agent()
    }

    #[cfg(feature = "agent-bridge")]
    pub(crate) fn agent_semantic_state(&self) -> (&'static str, Option<u32>, Option<u32>) {
        self.ivars().renderer.borrow().semantic_state_for_agent()
    }

    #[cfg(feature = "agent-bridge")]
    pub(crate) fn agent_command_output(&self, block_id: u32, max_bytes: usize) -> Option<String> {
        self.ivars()
            .renderer
            .borrow()
            .command_output_for_agent(block_id, max_bytes)
    }

    #[cfg(feature = "agent-bridge")]
    pub(crate) fn agent_title(&self) -> Option<String> {
        self.ivars().renderer.borrow().title().map(str::to_owned)
    }

    #[cfg(feature = "agent-bridge")]
    pub(crate) fn agent_session_modes(&self) -> (bool, bool, bool, bool) {
        let renderer = self.ivars().renderer.borrow();
        (
            renderer.application_cursor(),
            renderer.application_keypad(),
            renderer.newline_mode(),
            renderer.bracketed_paste(),
        )
    }

    /// Counts a marker in the complete primary buffer, including scrollback.
    #[doc(hidden)]
    pub fn buffer_occurrences_for_test(&self, needle: &str) -> usize {
        self.ivars()
            .renderer
            .borrow()
            .buffer_occurrences_for_test(needle)
    }

    /// `self` lights `cell`, a hidden tab's pane runs its ⌘-held pump sync over its own
    /// retained frame, then `self` clears. Results: acquired, survived, cleared by owner.
    #[doc(hidden)]
    pub fn custom_tab_link_hover_probe_for_test(
        &self,
        hidden: &TerminalView,
        cell: (u16, u16),
    ) -> [bool; 3] {
        let acquired = self.commit_link_hover_target(Some((self.retain(), Some(cell))));
        if let Some(window) = hidden.window() {
            let at = hidden.convertPoint_toView(NSPoint::new(1.0, 1.0), None);
            hidden.sync_link_hover_in(&window, true, true, Some(at));
        }
        let survived = self.ivars().link_cursor.get();
        self.commit_link_hover_target(None);
        [acquired, survived, !self.ivars().link_cursor.get()]
    }

    /// Lights `cell` through the post-guard commit a ⌘-held pointer sample reaches.
    #[doc(hidden)]
    pub fn light_link_hover_for_test(&self, cell: (u16, u16)) -> bool {
        self.commit_link_hover_target(Some((self.retain(), Some(cell))))
    }

    /// This pane's pump/`flagsChanged:` hover sync at window point `at`, with the window
    /// treated as key (offscreen harness windows never are).
    #[doc(hidden)]
    pub fn sync_link_hover_as_key_for_test(&self, armed: bool, at: NSPoint) {
        if let Some(window) = self.window() {
            self.sync_link_hover_in(&window, armed, true, Some(at));
        }
    }

    #[doc(hidden)]
    pub fn link_cursor_for_test(&self) -> bool {
        self.ivars().link_cursor.get()
    }

    /// The window point at the centre of `cell`, found through this pane's own `cell_at`
    /// so a sync at that point resolves exactly that cell.
    #[doc(hidden)]
    pub fn window_point_for_cell_for_test(&self, cell: (u16, u16)) -> Option<NSPoint> {
        let size = self.bounds().size;
        let (mut sum, mut count) = ((0.0, 0.0), 0.0);
        let mut y = 0.5;
        while y < size.height {
            let mut x = 0.5;
            while x < size.width {
                if self.cell_at(NSPoint::new(x, y)) == Some(cell) {
                    sum = (sum.0 + x, sum.1 + y);
                    count += 1.0;
                }
                x += 1.0;
            }
            y += 1.0;
        }
        (count > 0.0).then(|| {
            self.convertPoint_toView(NSPoint::new(sum.0 / count, sum.1 / count), None)
        })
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

    /// A window-coordinate point that the production prompt hit-test resolves to
    /// `(current, target)`, plus whether that point is in the Input Dock. The AppKit E2E
    /// uses the point to construct a real mouse event; it does not invoke the click action.
    #[doc(hidden)]
    pub fn prompt_click_point_for_test(
        &self,
        current: usize,
        target: usize,
    ) -> Option<(NSPoint, bool)> {
        let (device, candidate) = self
            .ivars()
            .renderer
            .borrow_mut()
            .prompt_click_point_for_test(current, target, current_time())?;
        let scale = self
            .window()
            .map_or(2.0, |window| window.backingScaleFactor())
            .max(1.0);
        let local = NSPoint::new(
            device[0] / scale,
            self.bounds().size.height - device[1] / scale,
        );
        Some((self.convertPoint_toView(local, None), candidate.is_dock()))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn prompt_click_state_for_test(&self) -> (bool, bool, bool) {
        self.ivars().renderer.borrow().prompt_click_state_for_test()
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
    pub(super) fn sync_resize_increments(&self) {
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
            cell_width_points: layout.cell_w / scale,
            cell_height_points: layout.cell_h / scale,
            bottom_points: layout.chrome_bottom / scale,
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
        iv.layer.borrow().setBackgroundColor(Some(&color));
    }

    /// Applies the pane-owned half of `window.opacity`.
    ///
    /// `CAMetalLayer.isOpaque` and its background alpha must agree with the drawable.
    /// The stable content container separately applies the NSWindow-level surface once per
    /// window after a broadcast. `layer_bg` is keyed on the packed colour, which does not
    /// move when only opacity does, so an opacity change explicitly invalidates that cache.
    ///
    /// A pane carries its layer when it moves between windows, so unchanged opacity needs
    /// no Core Animation work. Theme changes still reach `sync_layer_background`, whose own
    /// colour cache decides whether a new `CGColor` is required.
    ///
    /// The three routes to the value: `adopt_settings` (the settings window and `⌘⇧R`,
    /// through the broadcast), `viewDidMoveToWindow` (a pane arriving in a window), and the
    /// model pump, which is the only one that sees an edit made in `$EDITOR` —
    /// `Renderer::poll_settings_file` re-applies every row **inside** the renderer and
    /// tells nothing, so without the pump's check a live edit would move the clear alpha
    /// and leave the layer saying it is solid (`R9e-06`).
    pub(super) fn sync_window_opacity(&self, opacity: f64) {
        let iv = self.ivars();
        let opacity_changed = iv.window_opacity.replace(opacity) != opacity;
        if opacity_changed {
            iv.layer.borrow().setOpaque(window_is_opaque(opacity));
            iv.layer_bg.set(None);
        }
        if let Some(theme_bg) = self.theme_background() {
            self.sync_layer_background(theme_bg);
        }
        if opacity_changed {
            self.setNeedsDisplay(true);
        }
    }

    /// Makes AppKit chrome follow the terminal palette, not the macOS-wide appearance.
    ///
    /// Metal renders the terminal itself and already takes its colours from `Renderer::theme`,
    /// but custom tabs, traffic lights, and titlebar accessories are AppKit views. Pinning
    /// the owning terminal window to Aqua or Dark Aqua makes those two surfaces agree. The
    /// cache is keyed by the window pointer as well as the dark bit: a pane can move to
    /// another window, whose inherited appearance may differ even when its theme does not.
    pub(super) fn sync_window_appearance(&self, dark: bool) {
        let Some(window) = self.window() else { return };
        let key = (Retained::as_ptr(&window) as usize, dark);
        if window_appearance_is_current(self.ivars().window_appearance.get(), key.0, key.1) {
            return;
        }
        let name = unsafe {
            if dark {
                NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            }
        };
        let Some(appearance) = NSAppearance::appearanceNamed(name) else {
            return;
        };
        window.setAppearance(Some(&appearance));
        self.ivars().window_appearance.set(Some(key));
    }

    /// Performs a ring the session made, if the row asked for one.
    ///
    /// Which of the two acts it is comes from [`bell_action`], which is where the "only
    /// when the window is not key" rule lives and where it is tested — this function is
    /// the AppKit half and no test in this crate builds a window (`R9e-05`).
    pub(super) fn ring_bell(&self, mode: Option<mt_core::settings::BellMode>) {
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

    pub(super) fn resize_drawable(&self) {
        let iv = self.ivars();
        let window = self.window();
        let scale = window.as_ref().map_or(2.0, |w| w.backingScaleFactor());
        let bounds = self.bounds();
        let px = NSSize::new(bounds.size.width * scale, bounds.size.height * scale);
        let (header_visible, header_controls_visible, system_top_inset, custom_header_reservation) =
            window
                .as_ref()
                .and_then(|window| window.contentView().map(|content| (window, content)))
                .map_or((true, true, 0.0, 0.0), |(window, content)| {
                    let pane = self.convertRect_toView(bounds, None);
                    let content_bounds = content.bounds();
                    let content = content.convertRect_toView(content_bounds, None);
                    let pane = [
                        pane.origin.x,
                        pane.origin.y,
                        pane.size.width,
                        pane.size.height,
                    ];
                    let content_rect = [
                        content.origin.x,
                        content.origin.y,
                        content.size.width,
                        content.size.height,
                    ];
                    let owns_header = pane_owns_header(pane, content_rect);
                    let custom_header_reservation =
                        crate::window_background::custom_header_reservation(self)
                            .filter(|_| owns_header)
                            .unwrap_or(0.0);
                    (
                        owns_header,
                        if custom_header_reservation > 0.0 {
                            false
                        } else {
                            pane_owns_header_controls(pane, content_rect)
                        },
                        content_layout_top_inset(content, window.contentLayoutRect()),
                        custom_header_reservation,
                    )
                });
        // Store before changing the layer: if AppKit synchronously publishes another
        // layout notification, the KVO filter sees that this inset is already handled.
        iv.system_top_inset.set(system_top_inset);

        if px.width < 1.0 || px.height < 1.0 {
            iv.sized.set(false);
            return;
        }

        // A tab can be selected while AppKit is still handing it a zero-sized layout.
        // `sync_window_state` then deliberately leaves its clock paused. The first real
        // resize is the guaranteed recovery edge: restore residency now, keep the clock
        // paused through the renderer resize below, and resume it only at the end.
        let residency = window
            .as_ref()
            .map_or(DrawableResidencyAction::StaySuspended, |window| {
                self.sync_drawable_residency(window)
            });
        let drawable_ready = matches!(
            residency,
            DrawableResidencyAction::KeepResident | DrawableResidencyAction::Restore
        );

        // One CATransaction with actions disabled, so the drawable resize does not get
        // an implicit animation.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let layer = iv.layer.borrow().clone();
        layer.setContentsScale(scale);
        layer.setDrawableSize(if iv.drawable_suspended.get() {
            NSSize::new(1.0, 1.0)
        } else {
            px
        });
        CATransaction::commit();

        iv.sized.set(true);
        let mut renderer = iv.renderer.borrow_mut();
        // Before the resize, not after: this is the moment the stale texture stops
        // covering the whole layer, so the colour behind it has to be right already.
        self.sync_layer_background(renderer.theme.bg);
        renderer.resize_with_header_controls_insets(
            px.width,
            px.height,
            scale,
            header_visible,
            header_controls_visible,
            mt_gpu::HeaderInsets {
                system: system_top_inset,
                custom: custom_header_reservation,
            },
        );
        let now = current_time();
        if drawable_ready {
            renderer.invalidate_presentation_surface();
        } else {
            renderer.pacer.note_activity(now);
        }

        // A drawable is taken here only while the periodic link is down, which is the
        // state `viewWillStartLiveResize` puts the view in on purpose. That gives the
        // resize transaction exclusive presentation ownership and prevents a periodic
        // frame from landing between the new bounds and its matching contents.
        let link_down = iv.link.borrow().is_none();
        if self.inLiveResize() && link_down {
            // With the link down this is the only `poll_session` left, and the live
            // SIGWINCH a full-screen program gets is inert without it: the child writes
            // its repaint and nobody reads it until the drag ends.
            renderer.poll_session(now);
            self.encode_deferred_resize_frame(&mut renderer, now);
        }
        drop(renderer);

        self.invalidate_text_cursor_rects();

        // The drag stands the link down and `viewDidEndLiveResize` puts it back. If that
        // pairing ever broke, the window would never draw again — so the restart is also
        // asserted here, on every later geometry change.
        //
        // Gated on *our own* flag rather than on `link.is_none()`: at startup the link is
        // legitimately absent and `start_display_link` must not run until the window has
        // a screen, or it binds to no display and never fires (see its own note).
        if !self.inLiveResize() && iv.link_down_for_resize.replace(false) {
            iv.layer.borrow().setPresentsWithTransaction(false);
            self.start_display_link();
        }
        if matches!(residency, DrawableResidencyAction::Restore) {
            self.present_custom_tab_restore_frame();
        }
        if drawable_ready {
            self.resume_display_link();
        }
    }

    /// Keeps only the selected custom tab actively presenting at full drawable size.
    ///
    /// Hidden roots and their last layer-managed contents remain attached so PTY/model and
    /// compositing identity stay intact. Renderer fences are released, the existing clock
    /// rotates at most three 1x1 pool entries and then stops, and future drawable allocation
    /// stays at 1x1. Selecting the tab restores the real pixel size before the pacer is
    /// woken by `sync_window_state`.
    /// Returns the exact transition so callers seed only a newly restored layer.
    pub(super) fn sync_drawable_residency(&self, window: &NSWindow) -> DrawableResidencyAction {
        let unselected = !crate::window_background::is_selected_tab_view(self);
        let iv = self.ivars();
        let scale = window.backingScaleFactor();
        let bounds = self.bounds().size;
        let full_size = NSSize::new(bounds.width * scale, bounds.height * scale);
        let action = drawable_residency_action(
            unselected,
            iv.drawable_suspended.get(),
            full_size.width >= 1.0 && full_size.height >= 1.0,
        );
        let keep_retirement_source = unselected
            && iv.link.borrow().is_some()
            && (matches!(action, DrawableResidencyAction::Suspend)
                || iv.drawable_retirement.get().active());

        // Stop and release the source before changing the hidden layer unless this exact
        // suspension transition still needs its bounded 1x1 retirement callbacks.
        // CAMetalDisplayLink acquires the drawable carried by its update before calling
        // our delegate, so returning early from `on_frame` cannot prevent that
        // acquisition. Keeping even a paused source alive also keeps Core Animation's
        // full-size drawable acquisition active. A selected tab recreates one source
        // after its full drawable size has been restored.
        if unselected {
            self.cancel_display_link_activation_checks();
            if !keep_retirement_source {
                self.invalidate_display_link();
            }
        } else if matches!(action, DrawableResidencyAction::Restore) {
            // Invalidate the hidden generation before restoring drawable size. Delegate
            // callbacks and this transition share the main run loop, so after this call
            // no stale `1x1` retirement commit can be enqueued behind the restore frame.
            self.invalidate_display_link();
        }
        if matches!(action, DrawableResidencyAction::Suspend) {
            // Completed command buffers retain the full-size drawables they encoded.
            // Once the clock is paused they have no reuse value until this tab becomes
            // selected again, so drop those fences before shrinking the layer. This is
            // the difference between one 1x1 backing store and three parked viewport-
            // sized IOSurfaces per hidden tab.
            iv.renderer.borrow_mut().release_in_flight_frames();
        }
        let size = match action {
            DrawableResidencyAction::KeepResident => return action,
            DrawableResidencyAction::StaySuspended => return action,
            DrawableResidencyAction::Suspend => {
                iv.drawable_suspended.set(true);
                NSSize::new(1.0, 1.0)
            }
            DrawableResidencyAction::Restore => {
                // Clear only after a real drawable size exists. The caller keeps the
                // clock paused until the renderer and pacer have caught up.
                iv.drawable_suspended.set(false);
                full_size
            }
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // A pane owns one CAMetalLayer for its entire NSView lifetime. Replacing that
        // backing layer while its wrapper is hidden lets AppKit keep compositing the old
        // host even though the renderer submits to the new object — exactly the persistent
        // background-only tab seen in production. Suspending only releases in-flight
        // drawables and shrinks this stable layer; restoring expands the same hosted object.
        let layer = iv.layer.borrow().clone();
        layer.setContentsScale(scale);
        layer.setDrawableSize(size);
        if matches!(action, DrawableResidencyAction::Suspend) {
            // The shared Metal device and the layer-managed `contents` both stay intact.
            // Assigning `nil` to CAMetalLayer.contents manually prevents later presented
            // drawables from becoming the composited contents on real release builds,
            // even though command buffers still report successful submission. Shrinking
            // drawableSize and releasing renderer fences is the supported suspension
            // boundary; CAMetalLayer owns publication of its current IOSurface.
            iv.layer_bg.set(None);
        }
        CATransaction::commit();
        if matches!(action, DrawableResidencyAction::Suspend) && keep_retirement_source {
            iv.drawable_retirement.set(
                iv.drawable_retirement
                    .get()
                    .arm(iv.display_link_generation.get(), current_time()),
            );
            // The existing 20 Hz model pump is also the fail-stop watchdog. This adds no
            // timer and bounds a source even if Core Animation suppresses every update
            // after the wrapper becomes hidden.
            // A prior window-state transition may have paused the existing source. The
            // update callback owns drawable acquisition, so unpausing does not introduce
            // an application-side `nextDrawable` wait on this thread.
            self.sync_frame_rate_range();
            self.set_display_link_paused(false);
            // A pane whose first PTY worker is still pending does not yet own the normal
            // model pump. The same bounded pump callback supplies retirement's fail-stop
            // deadline and stops itself as soon as that retirement ends.
            self.start_model_pump();
        }
        if matches!(action, DrawableResidencyAction::Restore)
            && let Some(theme_bg) = self.theme_background()
        {
            self.sync_layer_background(theme_bg);
        }
        action
    }

    /// Bounded drawable-pool rotation using display-link-owned updates.
    ///
    /// The update already contains its drawable when the delegate begins. This path
    /// therefore cannot enter `CAMetalLayer::nextDrawable`, which is the blocking call
    /// that made the synchronous three-surface experiment unsuitable for production.
    pub(super) fn submit_suspended_retirement_update(
        &self,
        link: &CAMetalDisplayLink,
        update: &CAMetalDisplayLinkUpdate,
    ) -> bool {
        use objc2_metal::{
            MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLLoadAction,
            MTLRenderPassDescriptor, MTLStoreAction, MTLTexture,
        };
        use objc2_quartz_core::CAMetalDrawable;

        let iv = self.ivars();
        let source_is_current = iv
            .link
            .borrow()
            .as_deref()
            .is_some_and(|current| std::ptr::eq(current, link));
        let state = iv.drawable_retirement.get();
        let (state, update_action) = state.route_update(
            source_is_current,
            iv.drawable_suspended.get(),
            iv.display_link_generation.get(),
        );
        iv.drawable_retirement.set(state);
        let generation = match update_action {
            RetirementUpdate::Frame => return false,
            RetirementUpdate::Inactive => return true,
            RetirementUpdate::StaleSource => return true,
            RetirementUpdate::Attempt { generation } => generation,
        };
        #[cfg(debug_assertions)]
        iv.retirement_total_attempts
            .set(iv.retirement_total_attempts.get().saturating_add(1));

        // Consume the attempt before any fallible Objective-C work. A bad-sized update or
        // allocation failure terminates retirement instead of becoming a retry loop.
        let drawable = update.drawable();
        let texture = drawable.texture();
        let width = texture.width();
        let height = texture.height();
        let submitted = if width == 1 && height == 1 {
            let queue = iv.renderer.borrow().gpu().queue.clone();
            if let Some(buffer) = queue.commandBuffer() {
                let pass = MTLRenderPassDescriptor::renderPassDescriptor();
                let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
                attachment.setTexture(Some(&texture));
                attachment.setLoadAction(MTLLoadAction::Clear);
                attachment.setStoreAction(MTLStoreAction::Store);
                attachment.setClearColor(MTLClearColor {
                    red: 0.0,
                    green: 0.0,
                    blue: 0.0,
                    alpha: 0.0,
                });
                if let Some(encoder) = buffer.renderCommandEncoderWithDescriptor(&pass) {
                    encoder.endEncoding();
                    buffer.presentDrawable(ProtocolObject::from_ref(&*drawable));
                    buffer.commit();
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        let (state, should_stop) = iv
            .drawable_retirement
            .get()
            .finish_update(generation, submitted);
        iv.drawable_retirement.set(state);
        if should_stop {
            self.invalidate_display_link();
        }
        true
    }

    /// Cancels a retirement source when hidden-layer updates were suppressed.
    /// Called by the already-running model pump; no new timer or polling source exists.
    pub(super) fn cancel_expired_suspended_retirement(&self) {
        let iv = self.ivars();
        if !iv.drawable_retirement.get().expired(current_time()) {
            return;
        }
        self.invalidate_display_link();
    }

    /// Resumes presentation after the selected tab has regained a full drawable.
    pub(super) fn resume_display_link(&self) {
        let iv = self.ivars();
        if iv.link.borrow().is_some() {
            self.set_display_link_paused(false);
            return;
        }
        // A restored layer is only queued for publication in the Core Animation tree.
        // CAMetalDisplayLink binds to the layer's current display at initialization, so
        // creating it in this same call stack can bind to no display and stay silent.
        // A zero-delay selector runs on the next main-loop turn after AppKit commits the
        // visibility change. Coalesce resize and window-state callbacks into one restart.
        if iv.display_link_resume_armed.replace(true) {
            return;
        }
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(resumeDisplayLinkAfterTabActivation),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.0,
            ];
        }
    }

    /// Cancels both delayed halves of custom-tab activation. Closed, hidden and
    /// live-resizing panes must not retain a verifier capable of recreating presentation
    /// ownership after that ownership has deliberately moved elsewhere.
    pub(super) fn cancel_display_link_activation_checks(&self) {
        let iv = self.ivars();
        iv.display_link_resume_armed.set(false);
        iv.display_link_verify_armed.set(false);
        iv.display_link_verify_on_visibility.set(false);
        iv.display_link_verify_rebuilds.set(0);
        unsafe {
            NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(
                self.as_ref(),
                sel!(resumeDisplayLinkAfterTabActivation),
                None,
            );
            NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(
                self.as_ref(),
                sel!(verifyDisplayLinkAfterTabActivation),
                None,
            );
        }
    }

    /// Schedules exactly one liveness check for the currently resident selected source.
    /// Occlusion consumes the selector and records visibility debt instead of polling.
    pub(super) fn arm_display_link_activation_verifier(&self) {
        let iv = self.ivars();
        if iv.runtime_torn_down.get()
            || iv.drawable_suspended.get()
            || !crate::window_background::is_selected_tab_view(self)
            || iv.link.borrow().is_none()
            || self.inLiveResize()
            || iv.link_down_for_resize.get()
            || iv.display_link_verify_armed.replace(true)
        {
            return;
        }
        iv.display_link_verify_on_visibility.set(false);
        iv.display_link_verify_ticks.set(iv.ticks.get());
        #[cfg(debug_assertions)]
        iv.display_link_verifications
            .set(iv.display_link_verifications.get().saturating_add(1));
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(verifyDisplayLinkAfterTabActivation),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.05,
            ];
        }
    }

    pub(super) fn window_visible_for_presentation(&self, window: &NSWindow) -> bool {
        #[cfg(debug_assertions)]
        if let Some(visible) = self.ivars().window_visible_override.get() {
            return visible;
        }
        is_window_visible(window)
    }

    /// Drops a hidden tab's presentation source.
    ///
    /// Take the retain out of the `RefCell` before Objective-C messaging: framework code
    /// may turn the main run loop, but any callback then observes that no link is owned.
    pub(super) fn invalidate_display_link(&self) {
        let iv = self.ivars();
        iv.drawable_retirement
            .set(iv.drawable_retirement.get().cancel());
        let link = iv.link.borrow_mut().take();
        if let Some(link) = link {
            link.setPaused(true);
            link.invalidate();
        }
    }

    /// Reconciles the selected tab's existing presentation clock without replacing it.
    ///
    /// The link is retained outside the `RefCell` borrow before sending Objective-C
    /// messages, keeping this helper safe if framework code ever turns the run loop.
    pub(super) fn set_display_link_paused(&self, paused: bool) {
        let link = self.ivars().link.borrow().clone();
        if let Some(link) = link
            && link.isPaused() != paused
        {
            link.setPaused(paused);
        }
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn retained_in_flight_frames_for_test(&self) -> usize {
        self.ivars()
            .renderer
            .borrow()
            .retained_in_flight_frames_for_test()
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn drawable_device_resident_for_test(&self) -> bool {
        self.ivars().layer.borrow().device().is_some()
    }

    /// Current AppKit-owned strip over the full-size content view, in window points.
    /// Kept separate from `resize_drawable` so the KVO callback can cheaply discard
    /// content-layout changes that only reflect an ordinary window resize.
    pub(super) fn current_system_top_inset(&self) -> f64 {
        let Some(window) = self.window() else {
            return 0.0;
        };
        let Some(content) = window.contentView() else {
            return 0.0;
        };
        let bounds = content.bounds();
        let content = content.convertRect_toView(bounds, None);
        content_layout_top_inset(content, window.contentLayoutRect())
    }
}
