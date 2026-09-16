use super::*;

fn startup_bytes_must_reach_pty(bytes: &[u8]) -> bool {
    // A completed line may be satisfying a deliberate interactive startup command;
    // holding it for a prompt that command is itself blocking would deadlock startup.
    // Job-control keys and software flow control must likewise retain their ordinary
    // ability to interrupt or resume it.
    bytes.iter().any(|byte| {
        matches!(
            *byte,
            b'\r' | b'\n' | b'\x03' | b'\x04' | b'\x11' | b'\x13' | b'\x1a' | b'\x1c'
        )
    })
}

pub(super) fn startup_input_must_reach_pty(session: &Session, bytes: &[u8]) -> bool {
    startup_bytes_must_reach_pty(bytes)
        || session.is_alternate_screen()
        || session.foreground_reads_raw_input()
}

/// A shell created off the main thread after real window geometry is known.
pub struct PendingSession {
    spawned_at: WinSize,
    task: PendingSessionTask,
    completion: std::sync::Arc<PendingSessionCompletion>,
}

enum PendingSessionTask {
    Running(std::sync::mpsc::Receiver<std::io::Result<Session>>),
    Failed(std::io::Error),
}

type PendingSessionCallback = Box<dyn FnOnce() + Send + 'static>;

static TAB_TRACE_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

#[cfg(debug_assertions)]
#[derive(Default)]
struct InitialSessionSpawnGateState {
    blocked: bool,
    arrivals: u64,
    completions: u64,
}

#[cfg(debug_assertions)]
fn initial_session_spawn_gate() -> &'static (
    std::sync::Mutex<InitialSessionSpawnGateState>,
    std::sync::Condvar,
) {
    static GATE: std::sync::OnceLock<(
        std::sync::Mutex<InitialSessionSpawnGateState>,
        std::sync::Condvar,
    )> = std::sync::OnceLock::new();
    GATE.get_or_init(|| {
        (
            std::sync::Mutex::new(InitialSessionSpawnGateState::default()),
            std::sync::Condvar::new(),
        )
    })
}

/// Debug-only deterministic barrier immediately before an asynchronous initial session
/// resolves its CWD and forks. A harness owns one gate at a time and Drop always releases
/// every arrived worker, including while unwinding an assertion.
#[cfg(debug_assertions)]
pub struct InitialSessionSpawnGate {
    arrival_before: u64,
    completion_before: u64,
    released: bool,
}

#[cfg(debug_assertions)]
impl InitialSessionSpawnGate {
    pub fn arm() -> Self {
        let (lock, _) = initial_session_spawn_gate();
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(!state.blocked, "initial-session spawn gate already armed");
        state.blocked = true;
        Self {
            arrival_before: state.arrivals,
            completion_before: state.completions,
            released: false,
        }
    }

    pub fn wait_until_blocked(&self, timeout: std::time::Duration) -> bool {
        let (lock, condition) = initial_session_spawn_gate();
        let deadline = std::time::Instant::now() + timeout;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if state.arrivals > self.arrival_before {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let waited = condition
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = waited.0;
            if waited.1.timed_out() && state.arrivals <= self.arrival_before {
                return false;
            }
        }
    }

    pub fn release(&mut self) {
        if self.released {
            return;
        }
        let (lock, condition) = initial_session_spawn_gate();
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.blocked = false;
        self.released = true;
        condition.notify_all();
    }

    pub fn wait_until_completed(&self, timeout: std::time::Duration) -> bool {
        let (lock, condition) = initial_session_spawn_gate();
        let deadline = std::time::Instant::now() + timeout;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if state.completions > self.completion_before {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let waited = condition
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = waited.0;
            if waited.1.timed_out() && state.completions <= self.completion_before {
                return false;
            }
        }
    }
}

#[cfg(debug_assertions)]
impl Drop for InitialSessionSpawnGate {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(debug_assertions)]
fn wait_at_initial_session_spawn_gate() {
    let (lock, condition) = initial_session_spawn_gate();
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if !state.blocked {
        return;
    }
    state.arrivals = state.arrivals.saturating_add(1);
    condition.notify_all();
    while state.blocked {
        state = condition
            .wait(state)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

#[cfg(debug_assertions)]
fn note_initial_session_spawn_completed() {
    let (lock, condition) = initial_session_spawn_gate();
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    state.completions = state.completions.saturating_add(1);
    condition.notify_all();
}

#[derive(Default)]
struct PendingSessionCompletion {
    completed: std::sync::atomic::AtomicBool,
    callback: std::sync::Mutex<Option<PendingSessionCallback>>,
}

impl PendingSessionCompletion {
    fn completed() -> Self {
        Self {
            completed: std::sync::atomic::AtomicBool::new(true),
            callback: std::sync::Mutex::new(None),
        }
    }

    fn schedule(callback: PendingSessionCallback) {
        let Some(run_loop) = objc2_core_foundation::CFRunLoop::main() else {
            dispatch2::DispatchQueue::main().exec_async(move || Self::invoke(callback));
            return;
        };
        // SAFETY: Core Foundation publishes this immortal mode constant for work that
        // must also run while AppKit temporarily changes the loop's concrete mode.
        let Some(mode) = (unsafe { objc2_core_foundation::kCFRunLoopCommonModes }) else {
            dispatch2::DispatchQueue::main().exec_async(move || Self::invoke(callback));
            return;
        };
        let callback = std::sync::Mutex::new(Some(callback));
        let block = block2::RcBlock::new(move || {
            if let Some(callback) = callback
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                Self::invoke(callback);
            }
        });
        // SAFETY: `mode` is Core Foundation's own run-loop mode and `perform_block`
        // copies the block before this retained handle leaves scope.
        unsafe {
            run_loop.perform_block(Some(mode.as_ref()), Some(&block));
        }
        // `perform_block` schedules but deliberately does not wake the loop. Do both so a
        // completed shell is adopted now, not on the next 8–16 ms display turn.
        run_loop.wake_up();
    }

    fn invoke(callback: PendingSessionCallback) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr().lock(),
                b"mt-gpu: initial session completion callback panicked\n",
            );
        }
    }

    fn is_completed(&self) -> bool {
        self.completed.load(std::sync::atomic::Ordering::Acquire)
    }

    fn register(&self, callback: PendingSessionCallback) {
        let mut slot = self
            .callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.completed.load(std::sync::atomic::Ordering::Acquire) {
            drop(slot);
            Self::schedule(callback);
        } else {
            debug_assert!(slot.is_none(), "completion callback registered twice");
            *slot = Some(callback);
        }
    }

    fn complete(&self) {
        self.completed
            .store(true, std::sync::atomic::Ordering::Release);
        let callback = self
            .callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(callback) = callback {
            Self::schedule(callback);
        }
    }
}

enum PendingCwd {
    Policy(SessionStartPlan),
    Exact(std::path::PathBuf),
}

struct SessionStartPlan {
    policy: String,
    inherited: Option<std::path::PathBuf>,
    home: Option<std::path::PathBuf>,
}

impl SessionStartPlan {
    /// A directory that may be inherited by another tab before this plan's shell has
    /// emitted OSC 7. `repo` deliberately keeps the pre-walk seed: applying the same
    /// policy to the next tab resolves the same repository without filesystem work on
    /// AppKit's event path.
    fn inheritance_hint(&self) -> Option<std::path::PathBuf> {
        if self.policy == "home" {
            return self.home.clone();
        }
        self.inherited.clone().or_else(|| self.home.clone())
    }

    fn resolve(self) -> Option<std::path::PathBuf> {
        if self.policy == "home" {
            return self.home;
        }
        let same = self.inherited.or(self.home);
        if self.policy != "repo" {
            return same;
        }
        let from = same.clone()?;
        let mut dir = Some(from.as_path());
        while let Some(candidate) = dir {
            if candidate.join(".git").exists() {
                return Some(candidate.to_path_buf());
            }
            dir = candidate.parent();
        }
        same
    }
}

impl PendingSession {
    /// Whether receiving the result is now guaranteed not to block the renderer's thread.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.completion.is_completed()
    }

    /// Runs `callback` on the main run loop once the background result is ready.
    /// Register once: registration may race completion, and exactly one side schedules it.
    pub fn on_ready_main(&mut self, callback: impl FnOnce() + Send + 'static) {
        self.completion.register(Box::new(callback));
    }
}

/// Reedline asks for the cursor before repainting a new terminal size. Keep old
/// coordinate-addressed bytes on their old grid until that query, and finish the
/// repaint before issuing another SIGWINCH (one resize contains two queries).
#[derive(Clone, Copy)]
pub(super) struct NativeResize {
    pub(super) size: WinSize,
    pub(super) cell_px: (u16, u16),
    pub(super) bounded: bool,
    pub(super) deadline: f64,
    pub(super) paint_revision: u64,
    pub(super) awaiting_query: bool,
}

pub(super) fn describe_reflow(session: &Session) -> ReflowBase {
    ReflowBase {
        top_line: session.line_at_row(0),
        cols: session.cols(),
        rows: session.rows(),
        alternate: session.is_alternate_screen(),
        content_end: session.line_at_row(0)
            + session.view_offset() as u64
            + u64::from(feed_used_rows(session).saturating_sub(1)),
    }
}

pub(super) fn native_resize_prompt(session: &Session) -> bool {
    !session.child_exited
        && !session.is_alternate_screen()
        && matches!(
            session.semantic_phase(),
            SemanticPhase::Prompt | SemanticPhase::Input
        )
        && session.command_blocks().next_back().is_some_and(|block| {
            block.prompt_click == mt_core::PromptClickTransport::ClickEventsAbsolute
        })
}

impl Renderer {
    /// The Metal device and queue this terminal draws with.
    pub fn gpu(&self) -> &crate::gpu::Gpu {
        &self.ctx.gpu
    }

    /// The shared context, for opening another terminal against it.
    pub fn context(&self) -> &Rc<GpuContext> {
        &self.ctx
    }

    /// The glyph atlas. Borrowed rather than owned: other terminals draw from it too.
    pub fn atlas(&self) -> std::cell::Ref<'_, Atlas> {
        self.atlas_handle.atlas.borrow()
    }

    pub(super) fn atlas_mut(&self) -> std::cell::RefMut<'_, Atlas> {
        self.atlas_handle.atlas.borrow_mut()
    }

    pub fn gpu_timing_available(&self) -> bool {
        self.timers.iter().any(GpuTimer::is_available)
    }

    pub fn layout(&self) -> &GridLayout {
        &self.layout
    }

    /// Grid state at the renderer/session boundary.
    ///
    /// The AppKit resize E2E suite reads this after every window geometry change.  A
    /// `GridLayout` changing is only half of a resize: the PTY-backed model must have
    /// consumed the same `(cols, rows)`, and alternate-screen programs must remain on
    /// their own canvas while that happens. Keeping the observation here avoids giving
    /// the window layer access to the session itself.
    pub fn resize_state(&self) -> ResizeState {
        ResizeState {
            grid: (self.layout.cols, self.layout.rows),
            session_grid: self
                .session
                .as_ref()
                .map(|session| (session.cols(), session.rows())),
            alternate: self
                .session
                .as_ref()
                .is_some_and(|session| session.is_alternate_screen()),
            scrollback: self.session.as_ref().map_or(0, Session::scrollback_len),
            view_offset: self.session.as_ref().map_or(0, Session::view_offset),
            cursor: self.session.as_ref().map(Session::cursor),
        }
    }

    /// Fractional scroll state used by the AppKit resize E2E.
    ///
    /// The pair deliberately observes both halves of the visual contract: the animator
    /// says how far the gesture travelled, while `content_origin` says how far the
    /// picture travelled. A broken scroll can advance the first while leaving the second
    /// stationary and merely clipping rows at the viewport edge.
    #[doc(hidden)]
    pub fn scroll_probe_for_test(&self) -> (f64, f64, f64) {
        let dead_zone = self.anchor_gap().0;
        (
            self.scroll.visible_position(dead_zone),
            self.content_origin(),
            f64::from(self.feed_anchor_shift()),
        )
    }

    /// Whether a feed lift is in flight, for integration tests that cannot see `scroll`.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn feed_lift_active_for_probe(&self) -> bool {
        self.scroll.feed_is_animating()
    }

    /// Takes the layout the resize moved away from and starts a width-reflow settle.
    ///
    /// **Not armed during a drag.** A drag rewraps at every column count, so the stamp
    /// would reset twenty times a second and the grid would sit at the animation's start
    /// — offset and dim — for as long as the mouse was down, snapping into place only on
    /// release.
    ///
    /// **Not armed for a rows-only resize either.** No line changed its wrapping, yet the
    /// settle's map would say every surviving row came from one row over — the old
    /// index of the same line — and slide the whole grid a row for 420 ms. Whether that
    /// is real motion depends on which edge moved: the lattice is anchored to the pane's
    /// bottom, so the lower pane of a horizontal split (bottom edge fixed) draws each row
    /// where it was, while the upper pane (bottom edge is the divider) really did move
    /// its text a row. The renderer receives a size, not an edge, so it cannot tell the
    /// two apart and must animate neither.
    pub(super) fn arm_settle(&mut self, live_resizing: bool, width_reflow: bool) {
        let Some(session) = &mut self.session else {
            return;
        };
        let alternate = session.is_alternate_screen();
        let settle = session.take_settle();
        if !width_reflow {
            // A rows-only reshape invalidates any older settle's coordinates: left running
            // it would animate the new grid by a map of the geometry before the move.
            if self.settle_start.take().is_some() {
                self.settle = Settle::default();
                self.refresh_row_infos();
                self.slot_dirty.mark_row_info();
                self.mark_dirty();
            }
            return;
        }
        if live_resizing || !self.motion_enabled || alternate {
            // Under Reduce Motion the grid is simply in its new shape.
            // The table is still drained, or the next discrete resize would animate
            // against a layout from several resizes ago.
            return;
        }
        let Some(settle) = settle else { return };
        self.settle = settle;
        self.settle_start = Some(self.clock.now());
        self.pacer.note_animation(self.clock.now(), SETTLE_SECONDS);
        // The row buffer is what carries `prev_y`, and it is built from state that only
        // now says a settle is running — so it has to be rebuilt here rather than left
        // for whatever would have rebuilt it later in the frame.
        self.refresh_row_infos();
        self.slot_dirty.mark_row_info();
    }

    /// Recomputes the grid for a new drawable size.
    pub fn resize(&mut self, width_px: f64, height_px: f64, scale: f64) {
        self.resize_with_header_controls(
            width_px,
            height_px,
            scale,
            self.header_visible,
            self.header_controls_visible,
        );
    }

    /// Recomputes the grid and records whether this pane owns the window header.
    pub fn resize_with_header(
        &mut self,
        width_px: f64,
        height_px: f64,
        scale: f64,
        header_visible: bool,
    ) {
        self.resize_with_header_controls(
            width_px,
            height_px,
            scale,
            header_visible,
            header_visible,
        );
    }

    /// Recomputes the grid while keeping window-header controls independent from the
    /// band every top-row pane must reserve. A vertical split has multiple top panes but
    /// exactly one top-right owner for Settings.
    pub fn resize_with_header_controls(
        &mut self,
        width_px: f64,
        height_px: f64,
        scale: f64,
        header_visible: bool,
        header_controls_visible: bool,
    ) {
        self.resize_with_header_controls_inset(
            width_px,
            height_px,
            scale,
            header_visible,
            header_controls_visible,
            self.system_top_inset,
        );
    }

    /// Recomputes the grid with the unobscured-content inset supplied by AppKit.
    /// `FullSizeContentView` lets native titlebar accessories cover the drawable, so a
    /// tab group can change this value without changing the window's outer frame.
    pub fn resize_with_header_controls_inset(
        &mut self,
        width_px: f64,
        height_px: f64,
        scale: f64,
        header_visible: bool,
        header_controls_visible: bool,
        system_top_inset: f64,
    ) {
        self.geometry_ready = true;
        if self.header_controls_visible != header_controls_visible {
            self.header_controls_visible = header_controls_visible;
            if !header_controls_visible {
                self.settings_button_hovered = false;
                self.settings_button_hover_start = None;
            }
            self.chrome_dirty = true;
            self.mark_dirty();
        }
        self.header_visible = header_visible;
        self.system_top_inset = if system_top_inset.is_finite() {
            system_top_inset.max(0.0)
        } else {
            0.0
        };
        // A window dragged to a display with a different backing scale needs glyphs
        // rasterized for that scale. The context keys its atlases on scale, so this is
        // a lookup that usually finds an existing one rather than a rebuild.
        let font_size = self.atlas().font().size();
        if (self.atlas().font().scale() - scale).abs() > f64::EPSILON {
            match self.ctx.atlas_with_line_height(
                &self.font_family.clone(),
                font_size,
                scale,
                self.line_height,
            ) {
                Ok(handle) => {
                    self.text.set_atlas_texture(handle.texture.clone());
                    self.text.set_colour_texture(handle.colour());
                    self.atlas_handle = handle;
                    self.ctx.prune_unused_atlases();
                    self.text.reset_glyph_tables();
                    self.needs_warm = true;
                    self.decay.clear();
                    self.input_decay.clear();
                    self.input_typed.clear();
                    self.mark_dirty();
                }
                Err(error) => {
                    eprintln!("mt-gpu: could not rebuild font for {scale}x scale: {error}")
                }
            }
        }
        let chrome = self.chrome_wanted();
        let layout = GridLayout::session_with_header_inset(
            &self.atlas(),
            width_px,
            height_px,
            chrome,
            self.ui_zoom,
            self.header_visible,
            self.system_top_inset,
        );
        if (layout.cols, layout.rows) != (self.layout.cols, self.layout.rows)
            || layout.viewport != self.layout.viewport
            || layout.chrome_top != self.layout.chrome_top
            || layout.chrome_bottom != self.layout.chrome_bottom
        {
            write_column_buckets(&layout, &mut self.column_buckets);
            self.layout = layout;
            self.mark_dirty();
            self.chrome_dirty = true;
            // The selection is *not* dropped here any more. The anchors are absolute
            // lines, so what happens to them is decided by the rewrap itself — in
            // `resize_session`, which is where the rewrap actually is. Dropping them here
            // also missed two of the three ways to rewrap: `⌘±` and the interface scale
            // both resize the session without ever reaching this function.
        }
        self.flush_pty_resize();
    }

    /// Reshapes the session, and decides what the rewrap leaves the selection pointing at.
    ///
    /// Every rewrap in the app goes through here — the window drag, `⌘±`, the interface
    /// scale, and the chrome flip a full-screen program causes — because a rewrap
    /// renumbers absolute lines and the anchors are absolute lines. There were four call
    /// sites and only one of them dropped the selection, which is why a font-size change
    /// used to leave the wash on text nobody had chosen.
    ///
    /// [`selection_after_reflow`] owns the decision and is tested on its own.
    pub(super) fn resize_session(&mut self, size: WinSize, bounded: bool, notify_child: bool) {
        let cell_px = (self.layout.cell_w as u16, self.layout.cell_h as u16);
        // `view_offset` carries §5's fill as well as the user's scroll and only the
        // animator knows which (`ViewAnchor`); a parked primary answers for itself
        // (`ParkedPrimary`).
        let anchor = self
            .parked_primary
            .map_or_else(|| self.view_anchor(), |parked| parked.anchor);
        let Some(session) = &mut self.session else {
            return;
        };
        // Only Nu's native prompt uses Reedline's resize/CPR handshake. The
        // capability check keeps process inspection off non-native prompts.
        if self.native_resize.is_some() {
            // Direct font/chrome callers can change pixels without changing the
            // grid. Preserve their request for the flush after the native paint;
            // its row/column comparison alone cannot recover that update.
            self.pty_resize_pending = true;
            return;
        }
        if (session.cols(), session.rows()) != (size.cols, size.rows)
            && native_resize_prompt(session)
            && session.foreground_process_name().as_deref() == Some("nu")
        {
            session.notify_resize(size);
            self.native_resize = Some(NativeResize {
                size,
                cell_px,
                bounded,
                deadline: self.clock.now() + 1.0,
                paint_revision: 0,
                awaiting_query: true,
            });
            return;
        }
        let before = describe_reflow(session);
        // The cell metrics travel with every reshape, which is what makes `CSI 16 t` and
        // the pixel half of `CSI 14 t` / `?2048` answer real state: this is the only
        // function that runs for a window drag, a font-size change, the interface scale
        // *and* the chrome flip, so nothing can move the cell size without passing here.
        // Two stores; not a per-frame path.
        session.set_cell_size(cell_px.0, cell_px.1);
        session.resize_model(size, bounded, anchor);
        if notify_child {
            session.notify_resize(size);
        }
        let after = describe_reflow(session);
        // Claimed here and nowhere else, and before the early return below: it is
        // drain-once (`Term::take_reflow_map`), so a second reader would move the anchors
        // by a map of a different rewrap — and a map left parked would outlive the
        // transition it describes. The search does not compete for it; it is restarted
        // outright below.
        let map = session.take_reflow_map();
        self.finish_session_reflow(before, after, map);
        if notify_child {
            self.report_resize_geometry();
        }
    }

    /// The reported model has caught up with the PTY. Native CPR synchronization
    /// calls this after its boundary; synchronous resizes call it after the ioctl.
    pub(super) fn report_resize_geometry(&mut self) {
        let Some(session) = &self.session else { return };
        let geometry = session.in_band_size();
        if self.reported_in_band_size != Some(geometry) {
            let mut out = std::mem::take(&mut self.mouse_scratch);
            out.clear();
            if session.in_band_size_report(&mut out) && session.write(&out) {
                self.reported_in_band_size = Some(geometry);
            }
            self.mouse_scratch = out;
        }
    }

    pub(super) fn finish_session_reflow(
        &mut self,
        before: ReflowBase,
        after: ReflowBase,
        map: Option<mt_core::ReflowMap>,
    ) {
        if before == after {
            return;
        }
        // The search caches matches by absolute line, and a rewrap renumbers them. Its own
        // guard is a column change, which is not enough: a window *drag* rewraps at
        // unchanged columns, because the mid-drag passes are bounded and the unbounded one
        // lands on mouse-up with the size it already had. A review reproduced the result —
        // a settled `n/N` naming lines that no longer hold the query, and ⌘G gliding to
        // text without it. Restarting is cheap next to being confidently wrong: the sweep
        // is 283 µs per frame-slice and the panel says so while it runs.
        self.arm_scan();
        let kept = self
            .selection_anchor
            .zip(self.selection_head)
            .and_then(|(anchor, head)| {
                selection_after_reflow(anchor, head, before, after, map.as_ref())
            });
        match kept {
            Some((anchor, head)) => {
                self.selection_anchor = Some(anchor);
                self.selection_head = Some(head);
            }
            None => {
                self.selection_anchor = None;
                self.selection_head = None;
            }
        }
    }

    /// Reshapes the session to the layout when the two have drifted apart.
    ///
    /// Called by resize events and by frame rebuilds. Mouse-up also calls it directly:
    /// the foreground process must receive the final `TIOCSWINSZ` even when no later
    /// frame or size callback happens to arrive.
    pub(super) fn flush_pty_resize(&mut self) {
        if self.native_resize.is_some() {
            self.pty_resize_pending |= self.live_resizing;
            return;
        }
        let size = self.win_size();
        // Compared on `(cols, rows)`, not pixels: `setFrameSize:` arrives far more often
        // than the column count moves, and each change here is an ioctl and a redraw.
        let stale = self
            .session
            .as_ref()
            .is_some_and(|s| (s.cols(), s.rows()) != (size.cols, size.rows));
        // Only a column change has a settle worth animating (`arm_settle`). Mouse-up needs
        // no exception: its columns already match the last bounded pass, and
        // `a_real_drag_leaves_the_settle_nothing_to_travel` shows it has nothing to travel.
        let width_reflow = self
            .session
            .as_ref()
            .is_some_and(|session| session.cols() != size.cols);
        let live = self.live_resizing;
        let alternate = self
            .session
            .as_ref()
            .is_some_and(|session| session.is_alternate_screen());
        let reshape = should_resize_pty(live, self.pty_resize_pending, stale);
        let notify_child = should_notify_child(live, self.pty_resize_pending, stale, alternate);
        if (reshape || notify_child) && self.session.is_some() {
            // Feed overscan is a renderer-only view offset. Reflowing while it is in the
            // model would preserve that temporary top line as if the user had scrolled
            // there, and `sync_scroll_to_view` would make the mistake permanent. A resize
            // owns its own settle animation, so land the lift before reshaping.
            if self.scroll.feed_is_animating() {
                self.scroll.cancel_feed();
                self.apply_scroll(self.clock.now());
            }
            // Mid-drag the history rewrap is bounded to what fills the screen; the
            // pass on mouse-up takes the rest.
            self.resize_session(size, live, notify_child);
            // Keep the final unbounded pass armed until `viewDidEndLiveResize`, no
            // matter how many intermediate grids AppKit reports. Primary children are
            // notified there too; an alternate-screen child may already have received
            // each live grid, but its parked primary still needs this final full reflow.
            self.pty_resize_pending = live;
            if self.native_resize.is_some() {
                return;
            }
            // The rewrap moved `view_offset` on its own. Before the settle:
            // `arm_settle` rebuilds the row buffer, and that buffer carries the sub-line
            // shift this may have changed.
            self.sync_scroll_to_view();
            // The rewrap is the settle to animate, not Lift — and unlike
            // the chrome's, this one happens outside the pump entirely.
            self.rewrapped = true;
            self.arm_settle(live, width_reflow);
        }

        // A taller window widens §5's gap, the anchor fills more of it from history, and
        // the ceiling comes *down* — under a viewport that may already be above it.
        // `poll_session` clamps too and the app polls every frame, but this must not
        // depend on the order of two calls the window server drives: left above the
        // ceiling, `apply_scroll` asks for more history than exists, the model gives what
        // it has, and the content stops responding to the wheel. Measured: a viewport left
        // at 13.00 against a ceiling that had fallen to 9.00.
        let max = self.max_scroll();
        if self.scroll.position() > max {
            self.scroll.clamp(max);
        }
    }

    /// Starts the animation clock. Called once the first real frame arrives, so the
    /// epoch is not the process start.
    pub fn start_clock(&mut self, now: f64) {
        self.clock = Clock::new(now);
        self.cursor.set_epoch(now);
    }

    /// Spawns the shell. Called once the grid has a real size, so the child is told the
    /// truth in its first `TIOCGWINSZ`.
    ///
    /// The first pane of a window has no pane to inherit a directory from; a split does,
    /// and reaches [`Self::start_session_in`] instead.
    pub fn start_session(&mut self) {
        self.start_session_in(None);
    }

    /// Begins the ordinary first session without performing fork/exec on the main thread.
    ///
    /// `Session::spawn_in` owns no AppKit or Metal state. All values crossing the thread
    /// boundary are immutable spawn inputs, and the returned session is adopted back on
    /// the renderer's owning thread before any model pump can observe it.
    pub fn spawn_initial_session_async(&self) -> PendingSession {
        self.spawn_initial_session_async_resolved(
            PendingCwd::Policy(self.session_start_plan(None)),
            None,
        )
    }

    /// As [`Self::spawn_initial_session_async`], inheriting the directory reported by the
    /// terminal that opened this one before applying the new-tab directory policy.
    pub fn spawn_initial_session_async_in(&self, cwd: Option<&std::path::Path>) -> PendingSession {
        self.spawn_initial_session_async_resolved(
            PendingCwd::Policy(self.session_start_plan(cwd)),
            None,
        )
    }

    pub fn spawn_initial_session_async_in_with_tab_url(
        &self,
        cwd: Option<&std::path::Path>,
        tab_url: &str,
    ) -> PendingSession {
        self.spawn_initial_session_async_resolved(
            PendingCwd::Policy(self.session_start_plan(cwd)),
            Some(tab_url.to_owned()),
        )
    }

    /// As [`Self::spawn_initial_session_async`], but preserves an externally requested
    /// Finder/Services directory instead of applying the new-window directory policy.
    pub fn spawn_initial_session_async_at(&self, cwd: &std::path::Path) -> PendingSession {
        self.spawn_initial_session_async_resolved(PendingCwd::Exact(cwd.to_path_buf()), None)
    }

    pub fn spawn_initial_session_async_at_with_tab_url(
        &self,
        cwd: &std::path::Path,
        tab_url: &str,
    ) -> PendingSession {
        self.spawn_initial_session_async_resolved(
            PendingCwd::Exact(cwd.to_path_buf()),
            Some(tab_url.to_owned()),
        )
    }

    fn spawn_initial_session_async_resolved(
        &self,
        cwd: PendingCwd,
        tab_url: Option<String>,
    ) -> PendingSession {
        if !self.geometry_ready {
            return self.failed_initial_session(std::io::Error::other(
                "initial terminal geometry was unavailable before shell spawn",
            ));
        }
        let size = self.win_size();
        let theme = self.theme;
        let trace_started = (*TAB_TRACE_ENABLED
            .get_or_init(|| std::env::var_os("MT_TAB_TRACE").is_some()))
        .then(std::time::Instant::now);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let completion = std::sync::Arc::new(PendingSessionCompletion::default());
        let worker_completion = std::sync::Arc::clone(&completion);
        let worker = move || {
            #[cfg(debug_assertions)]
            wait_at_initial_session_spawn_gate();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(started) = trace_started {
                    eprintln!(
                        "mt-tab-worker: {:>8.3} ms worker started",
                        started.elapsed().as_secs_f64() * 1_000.0
                    );
                }
                let cwd = match cwd {
                    PendingCwd::Policy(plan) => plan.resolve(),
                    PendingCwd::Exact(cwd) => Some(cwd),
                };
                if let Some(started) = trace_started {
                    eprintln!(
                        "mt-tab-worker: {:>8.3} ms working directory resolved",
                        started.elapsed().as_secs_f64() * 1_000.0
                    );
                }
                Session::spawn_in_with_tab_url(size, theme, cwd.as_deref(), tab_url.as_deref())
            }))
            .unwrap_or_else(|_| {
                Err(std::io::Error::other(
                    "background session spawn task panicked",
                ))
            });
            let _ = sender.send(result);
            worker_completion.complete();
            #[cfg(debug_assertions)]
            note_initial_session_spawn_completed();
        };
        // `Session::spawn_in` performs bounded blocking work around forkpty/exec. Putting
        // those calls on libdispatch's shared global queue can exhaust its cooperative
        // worker budget after a burst of windows that close before adoption; later tabs
        // then queue forever without their blocks ever starting. A short detached OS
        // thread isolates each blocking spawn and exits immediately after publishing the
        // result, adding no idle thread, timer, or wakeup to a live terminal.
        if let Err(error) = std::thread::Builder::new()
            .name("mt-session-spawn".into())
            .spawn(worker)
        {
            return PendingSession {
                spawned_at: size,
                task: PendingSessionTask::Failed(std::io::Error::other(format!(
                    "could not start background session worker: {error}"
                ))),
                completion: std::sync::Arc::new(PendingSessionCompletion::completed()),
            };
        }
        let task = PendingSessionTask::Running(receiver);
        PendingSession {
            spawned_at: size,
            task,
            completion,
        }
    }

    /// Produces the ordinary deferred startup error without forking a child.
    fn failed_initial_session(&self, error: std::io::Error) -> PendingSession {
        PendingSession {
            spawned_at: self.win_size(),
            task: PendingSessionTask::Failed(error),
            completion: std::sync::Arc::new(PendingSessionCompletion::completed()),
        }
    }

    /// Adopts a shell started by [`Self::spawn_initial_session_async`].
    pub fn finish_initial_session(&mut self, pending: PendingSession) {
        let spawned_at = pending.spawned_at;
        let result = match pending.task {
            PendingSessionTask::Running(receiver) => receiver.recv().unwrap_or_else(|_| {
                Err(std::io::Error::other(
                    "background session spawn queue disconnected",
                ))
            }),
            PendingSessionTask::Failed(error) => Err(error),
        };
        self.adopt_spawned_session(result, spawned_at);
    }

    /// Where a new session actually starts: `shell.working_directory` applied to the
    /// directory the caller inherited.
    ///
    /// - `home` — always `$HOME`, whatever the pane that spawned this one was showing.
    /// - `same` — the inherited directory, falling back to `$HOME`. **The default, and
    ///   what the build did before there was a row**: a split opens where the pane it came
    ///   from was.
    /// - `repo` — the nearest ancestor of the inherited directory that contains `.git`,
    ///   falling back to `same` when there is none. A `.git` **file** counts as well as a
    ///   directory: that is what a worktree and a submodule have, and this repository is
    ///   itself checked out through worktrees.
    ///
    /// An unknown chip reads as the row's own default, `same`.
    ///
    /// Read at the spawn rather than applied by `apply_setting`, for the same reason
    /// `shell.command` is: the field is `Apply::Respawn`, so the answer is only ever needed
    /// at a fork, and reading it there means a change made in `$EDITOR` reaches the next
    /// `⌘T` with no reload machinery.
    pub(crate) fn session_start_dir(
        &self,
        inherited: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        self.session_start_plan(inherited).resolve()
    }

    /// Cheap pre-spawn CWD witness for a following burst-created tab.
    ///
    /// The actual `repo` walk remains on the worker; this value is fed through the same
    /// policy again if another Cmd-T arrives before OSC 7, preserving `same`, `home`, and
    /// `repo` semantics without blocking the main thread.
    pub fn session_start_inheritance_hint(
        &self,
        inherited: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        self.session_start_plan(inherited).inheritance_hint()
    }

    fn session_start_plan(&self, inherited: Option<&std::path::Path>) -> SessionStartPlan {
        let policy = self
            .settings
            .borrow()
            .get(mt_core::Field::ShellWorkingDirectory)
            .as_text()
            .unwrap_or_default()
            .to_string();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        SessionStartPlan {
            policy,
            inherited: inherited.map(std::path::Path::to_path_buf),
            home,
        }
    }

    /// As [`Self::start_session`], starting the shell in `cwd`.
    ///
    /// This is what makes a split, a tab or a window open where the pane it came from
    /// was: the splitting pane's own [`Self::session_cwd`], which OSC 7 reported.
    ///
    /// `None` — a fresh window with nothing to inherit from, or an inherit that came up
    /// empty — falls back to `$HOME`, same as every other terminal's new-window default.
    /// Without that fallback the shell starts in the *app process's* directory, `/` for a
    /// bundle launched from Finder.
    ///
    /// A directory that has since gone is not checked for here on purpose: `Pty::spawn_in`
    /// already treats a failed `chdir` as non-fatal — the child keeps the app's directory
    /// and the shell still starts — and a `Path::exists` ahead of the fork would only add
    /// a race between the two.
    ///
    /// Which of the three `shell.working_directory` policies applies is
    /// [`Self::session_start_dir`]'s answer; this method only hands the result to the
    /// spawn.
    pub fn start_session_in(&mut self, cwd: Option<&std::path::Path>) {
        let cwd = self.session_start_dir(cwd);
        self.start_session_resolved(cwd, None);
    }

    pub fn start_session_in_with_tab_url(&mut self, cwd: Option<&std::path::Path>, tab_url: &str) {
        let cwd = self.session_start_dir(cwd);
        self.start_session_resolved(cwd, Some(tab_url));
    }

    /// Starts a shell in an exact externally requested directory.
    ///
    /// Finder's “New Metalterm … Here” Services name a destination, rather than a directory
    /// inherited from another pane. Applying `shell.working_directory = home|repo` to it
    /// would make “Here” untrue, so this path deliberately bypasses that new-tab policy.
    pub fn start_session_at(&mut self, cwd: &std::path::Path) {
        self.start_session_resolved(Some(cwd.to_path_buf()), None);
    }

    pub fn start_session_at_with_tab_url(&mut self, cwd: &std::path::Path, tab_url: &str) {
        self.start_session_resolved(Some(cwd.to_path_buf()), Some(tab_url));
    }

    fn start_session_resolved(&mut self, cwd: Option<std::path::PathBuf>, tab_url: Option<&str>) {
        if self.session.is_some() {
            return;
        }
        let spawned_at = self.win_size();
        let result =
            Session::spawn_in_with_tab_url(spawned_at, self.theme, cwd.as_deref(), tab_url);
        self.adopt_spawned_session(result, spawned_at);
    }

    fn adopt_spawned_session(&mut self, result: std::io::Result<Session>, spawned_at: WinSize) {
        if self.session.is_some() {
            return;
        }
        match result {
            Ok(mut session) => {
                // A renderer may be retried after a failed spawn. Preserve genuine
                // typeahead, but retire the previous error the moment a child exists.
                if self.startup_error.is_some() {
                    self.startup_error.clear();
                }
                // Reconcile the settings-backed first-frame prediction with the exact
                // child that was spawned. In the ordinary path they are identical. A
                // settings edit racing the background spawn is allowed to correct the
                // layout here instead of leaving a dock attached to the wrong shell.
                let next = DockStartupState::configured(session.expects_edit_line());
                let dock_state_changed = self.dock_startup != next;
                self.dock_startup = next;
                let flush_typeahead_on_adoption = !session.expects_edit_line()
                    || startup_bytes_must_reach_pty(self.startup_error.typeahead());
                let cell_px = (self.layout.cell_w as u16, self.layout.cell_h as u16);
                session.set_cell_size(cell_px.0, cell_px.1);
                self.cursor_source_ready = false;
                // Reusing a renderer after a failed or explicitly closed session must not
                // compare the new PTY's revision counter with the old PTY's counter. Both
                // counters start at zero and can otherwise collide on the first report.
                self.dock_revision = 0;
                update_status_context_virtual_env(&mut self.status_bar_cwd, "");
                self.status_bar_cache.reset_session();
                self.chrome_dirty = true;
                self.native_suggestion = "";
                self.startup_prompt_input_sent = false;
                self.native_resize = None;
                self.session = Some(session);
                self.session_started = Some(std::time::Instant::now());
                // The child was born at `spawned_at`. Window restoration, a backing-scale
                // move or an early resize may have changed the answer while the worker was
                // running; only that difference owes a resize. An exact spawn must not get
                // a redundant initial SIGWINCH on its first rendered frame.
                self.pty_resize_pending = spawned_at != self.win_size();
                if dock_state_changed && self.geometry_ready {
                    let chrome_changed = self.chrome_wanted() != self.layout.chrome;
                    self.rewrapped |= self.sync_chrome();
                    if chrome_changed && !self.live_resizing {
                        // `sync_chrome` just reshaped the new, history-free session to the
                        // current layout and notified it. Nothing remains for a duplicate
                        // unbounded pass.
                        self.pty_resize_pending = false;
                    }
                }
                self.flush_pty_resize();
                // A completed line accepted while the worker was running can launch a
                // program immediately. Publish the current TIOCSWINSZ first: writing the
                // line before the synchronous ioctl left a scheduler race in which a fast
                // command could observe the geometry captured at spawn instead.
                if flush_typeahead_on_adoption
                    && !flush_startup_typeahead(
                        &mut self.startup_error,
                        self.session.as_ref().expect("session was just installed"),
                    )
                {
                    eprintln!("mt-gpu: startup typeahead exceeded the session input capacity");
                }
                // `MT_INPUT` types a command immediately at startup. Bring-up only: it
                // verifies input → shell → grid → pixels without GUI driving, and close
                // confirmation E2E relies on the foreground process existing as soon as
                // the session is adopted. `\n` in the value becomes a newline. Like real
                // typeahead, it must run only after adoption has reconciled PTY geometry.
                if let Ok(script) = std::env::var("MT_INPUT")
                    && !self
                        .session
                        .as_ref()
                        .expect("session was just installed")
                        .write(script.replace("\\n", "\r").as_bytes())
                {
                    eprintln!("mt-gpu: MT_INPUT exceeded the session input capacity");
                }
                // Started with the session it watches, not in `new`: a terminal whose pty
                // never came up has no `cwd` to report, and a `close_session` that ended
                // the watcher would have nothing to restart it from.
                if std::env::var("MT_PERFORMANCE_DISABLE_GIT_STATUS")
                    .is_ok_and(|value| value == "1")
                {
                    eprintln!("mt-performance: git status polling disabled for benchmark");
                } else {
                    self.git_watcher
                        .get_or_insert_with(mt_core::GitStatusWatcher::new);
                }
                // The file was read in `new`, before there was a child to give half of it
                // to. Everything that lives in the model has to be handed over now.
                self.adopt_session_settings();
                // `MT_SEARCH` arms the find bar at startup, the same bring-up path as
                // `MT_INPUT`: the highlight is geometry under the glyphs and a recolour
                // of the matched cells, and neither is reachable from a headless run
                // otherwise. Matches are re-found as output arrives, so the query can be
                // set before the text it will match exists.
                if let Ok(query) = std::env::var("MT_SEARCH") {
                    self.set_search_query(&query, 0.0);
                }
                // The design's substitution allow-list, until there is a config surface for
                // it. Gating by program name is the spec's other route and is not open to
                // us: our OSC 133 emits bare `A`/`B`/`C`/`D;status`, so the command record
                // carries timings and an exit code but no command line.
                if let Ok(list) = std::env::var("MT_SUBSTITUTE") {
                    self.allowed = detect::Allowed::from_list(&list);
                }
                // `MT_OVERLAY=palette|find` opens a panel at startup, the same bring-up
                // path as `MT_INPUT`: the overlay is keyboard-driven, and there is
                // otherwise no way to see one from a headless run. Settings left this
                // list when it became a window — `MT_SETTINGS_WINDOW=1` opens that.
                match std::env::var("MT_OVERLAY").as_deref() {
                    Ok("palette") => self.overlay.toggle(overlay::Kind::Palette),
                    Ok("find") => self.overlay.toggle(overlay::Kind::Find),
                    Ok(other) => eprintln!("metalterm: no overlay named `{other}`"),
                    Err(_) => {}
                }
            }
            Err(e) => {
                self.dock_startup = DockStartupState::Failed;
                self.chrome_dirty = true;
                if self.geometry_ready {
                    self.rewrapped |= self.sync_chrome();
                }
                let msg = format!(
                    "Could not start {}: {e}. Fix Shell settings, then reopen the tab.",
                    crate::elements::exit_footer::shell_leaf(&shell_name())
                );
                eprintln!("metalterm: {msg}");
                self.startup_error.set_error(&msg);
            }
        }
    }

    /// Queried only for file/image paste, never per frame or keystroke.
    pub fn foreground_process_name(&self) -> Option<String> {
        self.session.as_ref()?.foreground_process_name()
    }

    /// The directory this pane's shell last reported through OSC 7, for a split to open
    /// in. `None` before the first report, and from a pane with no session at all.
    ///
    /// A borrow rather than a `PathBuf`: the caller turns it into a `Path` and hands it
    /// straight to [`Self::start_session_in`], so nothing needs to own it.
    #[must_use]
    pub fn session_cwd(&self) -> Option<&str> {
        self.session.as_ref()?.local_cwd()
    }

    /// A remote OSC 7 path must clear a pre-start restoration fallback rather than being
    /// treated as a local directory for a fresh shell.
    #[must_use]
    pub fn has_remote_session_cwd(&self) -> bool {
        self.session.as_ref().is_some_and(Session::has_remote_cwd)
    }

    /// Whether the child has supplied content that makes the initial cursor/grid real.
    /// Used by the launch profiler to distinguish a responsive themed window from the
    /// first frame containing PTY output.
    #[doc(hidden)]
    #[must_use]
    pub fn startup_content_ready(&self) -> bool {
        self.cursor_source_ready
    }

    /// Ends this terminal's session, for a close the user asked for.
    ///
    /// Two things this does that letting `Drop` run does not.
    ///
    /// It is **reachable**. `Session::drop` needs the `Renderer` to be dropped, which needs
    /// the view to deallocate, which on the window path never happens: the window is built
    /// `releasedWhenClosed = false` (`app::make_window`) and Rust holds a `Retained` of it —
    /// the first window's for the life of the process. A closed window keeps its content
    /// view, which keeps this renderer, which kept this session: a shell, a pty and an
    /// undrained reader, per window the user ever closed.
    ///
    /// And it does not **stall the close**. `Session::close` moves the SIGHUP→SIGKILL
    /// escalation onto a detached thread; `Drop` runs the same shutdown synchronously, so
    /// up to 200 ms of it would land on the main thread inside the very gesture that asked
    /// for the window to go away.
    ///
    /// A close is not normally a restart: the caller (`teardown_window_runtime`) has
    /// already invalidated the display link and stopped the model pump, so no frame
    /// follows, and every reader of `session` is `Option`-shaped. The two native-completion
    /// fields are still reset because they describe this PTY's revision namespace and must
    /// never survive into a later session if the renderer is reused. The git watcher goes
    /// because it is the session's, not the window's — it polls the shell's `cwd`.
    ///
    /// Idempotent, and it has to be: a pane can be closed and its window closed after it.
    /// The second call takes `None` and does nothing at all.
    pub fn close_session(&mut self) {
        self.native_resize = None;
        self.restoration_surface = None;
        if let Some(session) = self.session.take() {
            session.close();
        }
        self.dock_startup = DockStartupState::Failed;
        self.startup_error.clear();
        self.inline_agent_dock = InlineAgentDock::Held;
        self.inline_agent_executable = None;
        self.inline_agent_raw_streak = 0;
        self.inline_agent_confirmed = false;
        self.session_started = None;
        self.dock_revision = 0;
        update_status_context_virtual_env(&mut self.status_bar_cwd, "");
        self.status_bar_cache.reset_session();
        self.chrome_dirty = true;
        self.native_suggestion = "";
        // Dropping the watcher drops the `Sender` its thread is parked on, which is the
        // only thing that ends it (`gitstatus.rs`: `Disconnected` breaks the loop).
        self.git_watcher = None;
    }

    /// Debug probes own inert child processes and must reap them before their short-lived
    /// test process exits. Production close remains asynchronous so UI gestures never
    /// wait for a shell; this seam deliberately performs the same shutdown synchronously.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn shutdown_session_for_probe(&mut self) {
        if let Some(mut session) = self.session.take() {
            session.shutdown();
        }
        self.close_session();
    }

    pub(super) fn win_size(&self) -> WinSize {
        WinSize {
            cols: self.layout.cols,
            rows: self.layout.rows,
            width_px: self.layout.viewport[0] as u16,
            height_px: self.layout.viewport[1] as u16,
        }
    }

    /// Sends bytes to the child. Called straight from the key handler, never coalesced
    /// into the frame loop, which is where the design spends its latency budget.
    pub fn send_input(&mut self, bytes: &[u8], now: f64, text_deletion: bool) -> bool {
        self.send_input_with_selection(bytes, now, text_deletion, false)
    }

    /// Event-backed input entry point used by AppKit's key and text-input callbacks.
    /// Keeping the hardware timestamp beside the ordinary send path lets the opt-in
    /// latency probe cover IME/encoding time without adding timestamp fields to every
    /// renderer or changing synthetic/test input.
    pub fn send_input_event(
        &mut self,
        bytes: &[u8],
        event_timestamp: f64,
        now: f64,
        text_deletion: bool,
    ) -> bool {
        let latency_session_id = if mt_core::latency::enabled() {
            self.session.as_ref().map(Session::latency_session_id)
        } else {
            None
        };
        if let Some(session_id) = latency_session_id {
            mt_core::latency::begin(session_id, event_timestamp, now);
        }
        let accepted = self.send_input_with_selection(bytes, now, text_deletion, false);
        if !accepted && let Some(session_id) = latency_session_id {
            mt_core::latency::cancel_unwritten(session_id);
        }
        accepted
    }

    /// Identifies the PTY which owns this renderer for the opt-in cross-thread latency
    /// trace. `None` is the asynchronous-startup interval before a session is adopted.
    pub fn latency_session_id(&self) -> Option<mt_core::latency::SessionId> {
        self.session.as_ref().map(Session::latency_session_id)
    }

    /// Sends the arrow which extends an input-dock selection without erasing the anchor
    /// that was armed immediately before this call.
    pub fn send_dock_selection_input(
        &mut self,
        bytes: &[u8],
        now: f64,
        text_deletion: bool,
    ) -> bool {
        self.send_input_with_selection(bytes, now, text_deletion, true)
    }

    /// Deletes the non-empty selection in the live custom input as one private ZLE edit.
    /// `None` leaves the physical key to the ordinary terminal encoder; `Some` means the
    /// selection owned it, including a failed PTY write which must beep rather than send a
    /// second, unrelated Backspace.
    pub fn delete_dock_selection(&mut self, event_timestamp: f64, now: f64) -> Option<bool> {
        let selection = self.dock_selection.filter(|_| self.dock_is_input())?;
        let line = self.session.as_ref()?.edit_line()?;
        // The band names `dock_text`, the exact report `diff_dock_text` last accepted.
        // A newer report that has not reached that reconciliation must fail closed rather
        // than apply old indices to new shell text.
        if self.dock_text != line.text() {
            return None;
        }

        let mut out = [0u8; 64];
        let len =
            super::dock_selection::encode_dock_selection_delete(&mut out, line.text(), selection)?;

        let latency_session_id = if mt_core::latency::enabled() {
            self.session.as_ref().map(Session::latency_session_id)
        } else {
            None
        };
        if let Some(session_id) = latency_session_id {
            mt_core::latency::begin(session_id, event_timestamp, now);
        }
        let accepted = self.send_input_with_selection(&out[..len], now, true, true);
        if !accepted {
            if let Some(session_id) = latency_session_id {
                mt_core::latency::cancel_unwritten(session_id);
            }
        } else {
            self.clear_dock_selection(now);
        }
        Some(accepted)
    }

    fn send_input_with_selection(
        &mut self,
        bytes: &[u8],
        now: f64,
        text_deletion: bool,
        preserve_dock_selection: bool,
    ) -> bool {
        if bytes.is_empty() {
            return true;
        }
        // A terminal-buffer selection is local UI, not an editable range in the child.
        // Any non-modifier key that produces input dismisses it — printable text, Return,
        // navigation and Escape alike — while the bytes still continue to the child.
        // Ordinary input also dismisses a dock selection; Shift+Left/Right is the one
        // exception because that input is extending the dock selection itself.
        if preserve_dock_selection {
            self.clear_grid_selection(now);
        } else {
            self.clear_selection(now);
        }
        if let Some(accepted) = self.route_startup_input(bytes) {
            if accepted {
                self.note_accepted_input(bytes, now, text_deletion);
            }
            return accepted;
        }
        // The edit-line report trails the keystroke that changes it. Do not leave a
        // candidate computed for the previous revision accept-able in that gap: a fast
        // `a`, Right sequence against `git st` must not append `atus` to `git sta`.
        // Shell-owned suggestions are safe because their own ZLE widget validates the
        // live BUFFER; this cache is terminal-owned and must invalidate eagerly.
        let native_before_input = self.native_suggestion;
        if !native_before_input.is_empty() {
            self.native_suggestion = "";
            self.chrome_dirty = true;
        }
        // The prediction half of the agent handoff: a learned name gets the dock's rows
        // before the shell can even start it, so the child is born at its final
        // geometry. The observation half — which teaches the names — lives in
        // `poll_session`. Releasing on generic Output instead would be too broad and
        // make every ordinary command resize. An empty Return starts no child and
        // captures nothing; an unlearned word is captured but releases nothing.
        let mut predicted = false;
        if bytes.iter().any(|byte| matches!(*byte, b'\r' | b'\n')) {
            let submitted = self.session.as_ref().and_then(|session| {
                if dock_owns_input(session, session.semantic_phase()) {
                    submitted_executable(dock_command(session).0).map(str::to_owned)
                } else {
                    None
                }
            });
            if let Some(executable) = submitted {
                predicted = agent_is_learned(&executable);
                self.inline_agent_executable = Some(executable);
                self.inline_agent_raw_streak = 0;
                self.inline_agent_confirmed = false;
                if predicted {
                    self.inline_agent_dock = InlineAgentDock::Submitted;
                    self.rewrapped |= self.sync_chrome();
                }
            }
        }
        let cancelling_submission =
            self.inline_agent_dock == InlineAgentDock::Submitted && bytes.contains(&b'\x03');
        if cancelling_submission {
            self.inline_agent_dock = InlineAgentDock::Held;
            self.inline_agent_executable = None;
            self.rewrapped |= self.sync_chrome();
        }
        let accepted = self.session.as_ref().is_some_and(|s| s.write(bytes));
        if !accepted {
            self.native_suggestion = native_before_input;
            if predicted {
                self.inline_agent_dock = InlineAgentDock::Held;
                self.inline_agent_executable = None;
                self.rewrapped |= self.sync_chrome();
            }
            return false;
        }
        self.note_accepted_input(bytes, now, text_deletion);
        true
    }

    /// Holds ordinary typeahead until the first real edit-line report, while preserving
    /// the terminal semantics of Return, job control and an interactive startup program.
    /// `None` means startup no longer owns routing and the normal send path should run.
    fn route_startup_input(&mut self, bytes: &[u8]) -> Option<bool> {
        // With asynchronous adoption the window is intentionally interactive before a
        // child exists. Buffer every shell's early typeahead here; non-zsh children flush
        // it immediately on adoption, while a dock-owning zsh waits for its real editor.
        if self.session.is_none() {
            return (self.dock_startup != DockStartupState::Failed)
                .then(|| append_startup_typeahead(&mut self.startup_error, bytes));
        }
        if !self.dock_startup.pending() {
            return None;
        }
        let direct = self
            .session
            .as_ref()
            .is_some_and(|session| startup_input_must_reach_pty(session, bytes));
        if !direct {
            return Some(append_startup_typeahead(&mut self.startup_error, bytes));
        }

        // Usually both the queued prefix and this key fit in the small typeahead buffer,
        // giving the session one atomic, ordered append. A bulk paste may not; flush the
        // human-sized prefix first, then let Session's existing 1 MiB bound judge it.
        if append_startup_typeahead(&mut self.startup_error, bytes) {
            let accepted = self
                .session
                .as_ref()
                .is_some_and(|session| flush_startup_typeahead(&mut self.startup_error, session));
            // A full session queue has not lost the bytes: they remain in our bounded
            // queue and the readiness pump will retry them.
            return Some(accepted || !self.startup_error.typeahead().is_empty());
        }
        let session = self
            .session
            .as_ref()
            .expect("direct startup input has a session");
        if !flush_startup_typeahead(&mut self.startup_error, session) {
            return Some(false);
        }
        Some(session.write(bytes))
    }

    fn note_accepted_input(&mut self, bytes: &[u8], now: f64, text_deletion: bool) {
        if !self.shell_reached_prompt() {
            self.startup_user_input_seen = true;
        }
        if self.focused_block.take().is_some() {
            self.refresh_row_infos();
            self.slot_dirty.mark_row_info();
        }
        // Typing means you want to see what you are typing. Every terminal snaps back
        // to the live screen here, and a shell that echoed into a viewport you were not
        // looking at would be unusable.
        self.scroll_to_bottom(now);
        if text_deletion {
            self.input_decay.arm(now);
        } else if is_printable_keystroke(bytes) {
            // The other half of the typed-input rule. A program that draws its own prompt echoes
            // the character back as output, so the only evidence it was *typed* is this key —
            // the same evidence the design requires before a removal may come apart.
            self.input_typed.arm(now);
        }
        self.cursor.note_keystroke(now);
        self.pacer.note_activity(now);
    }

    /// Inserts the native inline suffix through the PTY, so ZLE remains the single source
    /// of truth for the editable buffer. Returns false when Right must retain its ordinary
    /// cursor-movement meaning (including for shell-owned autosuggestions).
    pub fn accept_native_suggestion(&mut self, now: f64) -> bool {
        if self.dock_selection.is_some() {
            return false;
        }
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        if !dock_owns_input(session, session.semantic_phase()) {
            return false;
        }
        let Some(line) = session.edit_line() else {
            return false;
        };
        if !line.suggestion().is_empty() {
            return false;
        }
        let Some(suffix) = mt_core::inline_suffix(line.text(), line.cursor()) else {
            return false;
        };
        if suffix != self.native_suggestion {
            return false;
        }

        // Hide it immediately. This prevents key repeat from inserting the suffix twice
        // before the shell's next buffer report arrives.
        self.native_suggestion = "";
        self.chrome_dirty = true;
        let accepted = self.send_input(suffix.as_bytes(), now, false);
        if !accepted {
            self.native_suggestion = suffix;
        }
        accepted
    }

    /// Reports a pointer event to the child, if it asked to see them.
    ///
    /// Returns true when the report was sent, which is the caller's signal to leave the
    /// gesture alone: a program running the mouse owns selection and scrolling too, and
    /// the terminal doing both would fight it.
    pub fn report_mouse(
        &mut self,
        kind: MouseEvent,
        button: Button,
        cell: (u16, u16),
        pixel: Option<(u32, u32)>,
        modifiers: MouseModifiers,
        now: f64,
    ) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let tracking = session.mouse_tracking();
        if !tracking.wants(kind) {
            return false;
        }
        let mut out = std::mem::take(&mut self.mouse_scratch);
        out.clear();
        let sent = if tracking.sgr_pixels() {
            match pixel {
                Some((x, y)) => {
                    mouse::encode_pixels(tracking, kind, button, x, y, modifiers, &mut out)
                }
                None => false,
            }
        } else {
            mouse::encode(tracking, kind, button, cell.0, cell.1, modifiers, &mut out)
        };
        let accepted = !sent || session.write(&out);
        if sent {
            if accepted {
                self.pacer.note_input_activity(now);
            } else {
                eprintln!("mt-gpu: input queue rejected a mouse report");
            }
        }
        self.mouse_scratch = out;
        sent
    }

    /// Whether DECSET 1003 currently requires ordinary pointer-motion events.
    pub fn tracks_mouse_motion(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.mouse_tracking().wants(MouseEvent::Motion))
    }

    /// Whether the active mouse format needs one host device-coordinate sample.
    pub fn mouse_reports_pixels(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.mouse_tracking().sgr_pixels())
    }

    /// Sends the DECSET 1004 focus edge, if requested and not already acknowledged.
    pub fn report_focus(&mut self, focused: bool, now: f64) -> bool {
        let Some(session) = &self.session else {
            self.reported_focus = None;
            return false;
        };
        let Some(bytes) = session.focus_report(focused) else {
            self.reported_focus = None;
            return false;
        };
        if self.reported_focus == Some(focused) {
            return false;
        }
        if session.write(bytes) {
            self.reported_focus = Some(focused);
            self.pacer.note_activity(now);
            true
        } else {
            false
        }
    }

    /// Resolves the palette to light or dark and tells the child — `R7-02b-01`, the half
    /// of H13 the model already had and nothing called.
    ///
    /// Two things, and they are deliberately not one. **The value is always recorded**, so
    /// `?996n` answers the palette actually in force rather than the model's default of
    /// dark; a query is a question the child asked and it must be told the truth whether
    /// or not it subscribed to reports. **The report only goes out on a real flip**, and
    /// only to a program that asked with `?2031` — `color_scheme_report` returns `None`
    /// otherwise, and nothing may go out unasked: a shell sitting at a prompt would print
    /// the report at the user, which is `focus_report`'s rule one seam over.
    ///
    /// The dedup is on the **bit**, not on the theme: twenty-two palettes resolve to two
    /// answers, and switching between two dark ones is not news to the child. At session
    /// start the mode is off by construction, so this records the value and emits nothing.
    /// Returns whether bytes actually went to the child, which is `report_focus`'s
    /// signature and is what makes the dedup measurable: the recorded bit is set either
    /// way, so a test that reads it cannot tell a suppressed report from a sent one.
    pub(super) fn report_color_scheme(&mut self, dark: bool) -> bool {
        let Some(session) = &mut self.session else {
            self.reported_color_scheme = None;
            return false;
        };
        session.set_color_scheme(dark);
        let Some(bytes) = session.color_scheme_report() else {
            self.reported_color_scheme = None;
            return false;
        };
        if self.reported_color_scheme == Some(dark) {
            return false;
        }
        if session.write(bytes) {
            self.reported_color_scheme = Some(dark);
            return true;
        }
        false
    }

    /// Converts wheel lines to cursor keys under DECSET 1007. `None` means the mode did
    /// not claim the wheel; `Some` says it did and whether all bytes entered the queue.
    pub fn alternate_scroll(&mut self, up: bool, lines: usize, now: f64) -> Option<bool> {
        let session = self.session.as_ref()?;
        let keys = session.alternate_scroll_keys(up)?;
        let mut out = std::mem::take(&mut self.mouse_scratch);
        out.clear();
        out.reserve(keys.len().saturating_mul(lines));
        for _ in 0..lines {
            out.extend_from_slice(keys);
        }
        let accepted = session.write(&out);
        if accepted {
            self.pacer.note_input_activity(now);
        }
        self.mouse_scratch = out;
        Some(accepted)
    }

    pub fn alternate_scroll_active(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.alternate_scroll_keys(true).is_some())
    }

    /// The terminal model's grid cursor. UI that needs the caret's visual position must
    /// use [`Self::input_method_rect`]: while the dock owns input these coordinates point
    /// at the hidden shell echo, not at the caret the user can see.
    pub fn cursor_cell(&self) -> (u16, u16) {
        self.session.as_ref().map_or((0, 0), Session::cursor)
    }

    /// The active input caret's rectangle in drawable pixels, with a top-left origin.
    ///
    /// AppKit uses this to place the input-source and composition candidate windows. The
    /// terminal's model cursor is not sufficient: at a prompt its row is hidden and the
    /// visible caret lives in the custom dock. Returning the model cell was why macOS put
    /// its language badge beside the first feed row instead of beside the input.
    pub fn input_method_rect(&self) -> [f64; 4] {
        let layout = &self.layout;
        if self.dock_is_input() {
            if let Some(geometry) = self.dock_geometry {
                return [
                    geometry.text_x + geometry.caret_cells * geometry.cell,
                    geometry.row_top,
                    geometry.cell,
                    geometry.row_h,
                ];
            }

            // The prompt can become input between the parser pump and the chrome rebuild.
            // Keep the system UI by the dock for that one frame instead of falling back
            // to the hidden grid cursor. The next prepared frame supplies exact geometry.
            return [
                layout.pad_x,
                layout.card_row_y(),
                layout.cell_w,
                layout.cell_h,
            ];
        }

        let (col, live_row) = self.cursor_cell();
        let view_row = cursor_view_row(f64::from(live_row), self.applied_scroll_lines, layout.rows)
            // A program can request composition while its live cursor is below a scrolled-back
            // viewport. AppKit still needs a valid on-screen anchor, so use the bottom row.
            .unwrap_or_else(|| f64::from(layout.rows.saturating_sub(1)));
        let row_index = view_row.floor().max(0.0) as usize;
        let y = self.rows.get(row_index).map_or_else(
            || layout.row_y(row_index.min(usize::from(u16::MAX)) as u16),
            |row| f64::from(row.y),
        );
        [layout.column_x(col), y, layout.cell_w, layout.cell_h]
    }

    /// Updates the uncommitted input-method composition shown at the active caret.
    pub fn set_preedit(&mut self, text: &str, now: f64) {
        if self.preedit == text {
            return;
        }
        // Composition is typing before it has bytes to send. Clear as soon as preedit
        // starts so CJK input behaves like a direct printable keystroke rather than
        // leaving the old terminal selection under the marked text.
        if !text.is_empty() {
            self.clear_selection(now);
        }
        self.preedit.clear();
        self.preedit.push_str(text);
        self.chrome_dirty = true;
        self.pacer.note_activity(now);
    }

    /// Whether the child is currently running the mouse.
    pub fn mouse_tracking_active(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.mouse_tracking().active())
    }

    /// Chooses exactly one owner for a secondary-click gesture.
    ///
    /// Full-screen TUIs normally identify themselves with the alternate screen, while primary-
    /// screen programs can explicitly own the pointer through a mouse-reporting mode. That
    /// explicit ownership keeps the existing PTY route; without it, an alternate screen or a
    /// Metalterm overlay suppresses actions for the terminal beneath it. Sampling those existing
    /// bits keeps the default shell path exact without process polling, screen-content heuristics
    /// or resident state.
    #[must_use]
    pub fn secondary_click_action(&self) -> SecondaryClickAction {
        if self.mouse_tracking_active() {
            SecondaryClickAction::ReportToChild
        } else if self.alt_screen() || self.overlay_has_focus() {
            SecondaryClickAction::Ignore
        } else {
            SecondaryClickAction::OpenNativeMenu
        }
    }

    /// Takes a pending OSC 52 clipboard write for the shell to put on the pasteboard.
    ///
    /// `clipboard.osc52 = off` drops it here rather than earlier. The request is still
    /// **taken**, so the pending slot cannot fill up with writes nobody will collect; what
    /// `off` removes is the answer, and with it every route to `NSPasteboard`.
    pub fn take_clipboard_request(&mut self) -> Option<String> {
        let taken = self.session.as_mut()?.take_clipboard_request();
        if self.clipboard_write { taken } else { None }
    }

    /// Takes a pending desktop notification (`OSC 9`, `OSC 777`) for the shell to post.
    ///
    /// No setting gates this the way `clipboard.osc52` gates a paste: the notification a
    /// program raises is text the user is already looking at a terminal for, and macOS
    /// owns the real switch — Notification Centre's own permission, which the user grants
    /// or refuses per app.
    pub fn take_notification(&mut self) -> Option<mt_core::Notification> {
        self.session.as_mut()?.take_notification()
    }

    /// Whether OSC 52 writes reach the pasteboard, for the test that measures it.
    #[must_use]
    pub fn clipboard_write_allowed(&self) -> bool {
        self.clipboard_write
    }

    /// `window.close_on_exit`, for the pane deciding what to do about a dead child.
    #[must_use]
    pub fn close_on_exit(&self) -> bool {
        self.close_on_exit
    }

    /// Takes a ring the shell has not performed yet, and what to do about it.
    ///
    /// `None` almost always: this is asked on every pump and a `BEL` is rare. The mode
    /// comes back with it so `mt-shell` needs no second read, and it is **this** mode —
    /// the one in force now, not the one in force when the byte arrived.
    pub fn take_bell(&mut self) -> Option<mt_core::settings::BellMode> {
        if !std::mem::take(&mut self.bell_pending) {
            return None;
        }
        match self.bell {
            mt_core::settings::BellMode::Off => None,
            mode => Some(mode),
        }
    }

    /// `window.bell`, for the test that measures the row reaching it.
    #[must_use]
    pub fn bell_mode(&self) -> mt_core::settings::BellMode {
        self.bell
    }

    /// `window.opacity`, for the view that owns the `NSWindow` and its layer.
    #[must_use]
    pub fn window_opacity(&self) -> f64 {
        self.window_opacity
    }

    /// Whether the window's header and status backgrounds share `window.opacity`.
    #[must_use]
    pub fn transparent_bars(&self) -> bool {
        self.transparent_bars
    }

    /// Alpha selected for the existing header/status band geometry.
    #[must_use]
    pub(super) fn chrome_alpha(&self) -> f32 {
        if self.transparent_bars {
            self.window_opacity as f32
        } else {
            1.0
        }
    }

    /// The clear colour as the drawable actually takes it: sRGB linearised, and
    /// **premultiplied** by [`Self::window_opacity`], which is what a `CAMetalLayer`
    /// composites with. Split out of `encode_frame` so a test can read the number without
    /// a drawable.
    #[must_use]
    pub fn clear_color_rgba(&self) -> [f64; 4] {
        let bg = self.clear_srgb;
        let a = self.window_opacity;
        [
            srgb_to_linear(bg[0]) * a,
            srgb_to_linear(bg[1]) * a,
            srgb_to_linear(bg[2]) * a,
            a,
        ]
    }
}

#[cfg(test)]
mod pending_completion_tests {
    use super::{PendingSessionCallback, PendingSessionCompletion};

    #[test]
    fn completion_state_changes_only_when_the_worker_finishes() {
        let completion = PendingSessionCompletion::default();
        assert!(!completion.is_completed());
        completion.complete();
        assert!(completion.is_completed());
    }

    #[test]
    fn a_callback_panic_does_not_cross_the_system_callback_boundary() {
        let callback: PendingSessionCallback = Box::new(|| panic!("contained callback panic"));
        PendingSessionCompletion::invoke(callback);
    }
}
