use super::lifecycle::DrawableResidencyAction;
use super::*;

const DEFAULT_LATENCY_AUTORUN_INTERVAL_SECONDS: f64 = 0.060;
type LinkHoverTarget = Option<(Retained<TerminalView>, Option<(u16, u16)>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LatencyAutorunEvent {
    characters: &'static str,
    key_code: u16,
    deletion: bool,
}

const EDITING_COMMANDS: &[&[u8]] = &[b"git st", b"cargo cl", b"docker co"];

fn latency_autorun_editing() -> bool {
    *LATENCY_AUTORUN_EDITING.get_or_init(|| {
        std::env::var("MT_INPUT_LATENCY_AUTORUN_PATTERN").is_ok_and(|value| value == "editing")
    })
}

/// The exact interactive regression workload: several command prefixes which produce a
/// deterministic native suggestion, each followed by enough physical Backspaces to empty
/// the line. The index arithmetic keeps the opt-in driver allocation-free.
fn latency_autorun_event(mut index: usize, editing: bool) -> LatencyAutorunEvent {
    if !editing {
        return LatencyAutorunEvent {
            characters: "x",
            key_code: 7,
            deletion: false,
        };
    }

    let cycle = EDITING_COMMANDS
        .iter()
        .map(|command| command.len() * 2)
        .sum::<usize>();
    index %= cycle;
    for command in EDITING_COMMANDS {
        if index < command.len() {
            let (characters, key_code) = match command[index] {
                b'a' => ("a", 0),
                b'c' => ("c", 8),
                b'd' => ("d", 2),
                b'e' => ("e", 14),
                b'g' => ("g", 5),
                b'i' => ("i", 34),
                b'k' => ("k", 40),
                b'l' => ("l", 37),
                b'o' => ("o", 31),
                b'r' => ("r", 15),
                b's' => ("s", 1),
                b't' => ("t", 17),
                b' ' => (" ", 49),
                byte => unreachable!("editing workload contains unsupported byte {byte}"),
            };
            return LatencyAutorunEvent {
                characters,
                key_code,
                deletion: false,
            };
        }
        index -= command.len();
        if index < command.len() {
            return LatencyAutorunEvent {
                characters: "\x7f",
                key_code: keys::vk::DELETE,
                deletion: true,
            };
        }
        index -= command.len();
    }
    unreachable!("editing workload cycle is non-empty")
}

pub(super) fn latency_autorun_delay_seconds(value: Option<&str>) -> f64 {
    value
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && (16.0..=1_000.0).contains(value))
        .map_or(DEFAULT_LATENCY_AUTORUN_INTERVAL_SECONDS, |value| {
            value / 1_000.0
        })
}

thread_local! {
    /// Off-main-thread first-session work waiting to be adopted by its view.
    ///
    /// This state exists only between first-frame submission and spawn completion. Keeping
    /// it in the per-view ivars permanently charged every pane for a startup-only handle
    /// and broke the repository's RAM baseline. All access is on AppKit's main thread;
    /// teardown and the completion callback both remove by the stable Objective-C address.
    static PENDING_INITIAL_SESSIONS: RefCell<Vec<PendingInitialSession>> =
        const { RefCell::new(Vec::new()) };
    /// One synchronous `keyDown:` -> text-input transaction, plus the last plain-text
    /// commit that is safe to repeat when AppKit's ApplePressAndHold policy consumes an
    /// OS repeat without calling `insertText:`. Main-thread and owner-tagged so this does
    /// not enlarge every pane and a focus change can never replay another pane's text.
    static TEXT_INPUT_STATE: RefCell<TextInputState> = RefCell::new(TextInputState::default());
    /// Last OSC 7 directory observed for each pane while restoration is enabled.
    ///
    /// Keeping this launch-wide and opt-in avoids growing every `TerminalView` for a
    /// feature that is off by default. Entries are main-thread-only, removed with their
    /// pane, and the whole table is released immediately when restoration is disabled.
    static RESTORATION_CWDS: RefCell<Vec<(usize, Option<String>)>> =
        const { RefCell::new(Vec::new()) };
}

pub(crate) fn clear_restoration_cwd_cache() {
    RESTORATION_CWDS.with_borrow_mut(Vec::clear);
}

fn update_restoration_cwd(
    entries: &mut Vec<(usize, Option<String>)>,
    owner: usize,
    cwd: Option<&str>,
    remote: bool,
) -> bool {
    if let Some((_, previous)) = entries
        .iter_mut()
        .find(|(candidate, _)| *candidate == owner)
    {
        if previous.as_deref() == cwd {
            return false;
        }
        // Before a new shell emits OSC 7, retain the restored local directory so an
        // immediate re-encode remains idempotent. A remote report is an authoritative
        // replacement, but is represented as `None`: it must not become a local target.
        if cwd.is_none() && !remote {
            return false;
        }
        *previous = cwd.map(str::to_owned);
        return true;
    }
    entries.push((owner, cwd.map(str::to_owned)));
    cwd.is_some() || remote
}

pub(crate) fn seed_restoration_cwd_cache(view: &TerminalView, cwd: &str) {
    let owner = view.text_input_owner();
    RESTORATION_CWDS.with_borrow_mut(|entries| {
        if let Some((_, cached)) = entries
            .iter_mut()
            .find(|(candidate, _)| *candidate == owner)
        {
            *cached = Some(cwd.to_owned());
        } else {
            entries.push((owner, Some(cwd.to_owned())));
        }
    });
}

fn cached_restoration_cwd(owner: usize) -> Option<String> {
    RESTORATION_CWDS.with_borrow(|entries| {
        entries
            .iter()
            .find(|(candidate, _)| *candidate == owner)
            .and_then(|(_, cwd)| cwd.clone())
    })
}

fn resolve_session_cwd(
    local: Option<&str>,
    remote: bool,
    cached: impl FnOnce() -> Option<String>,
) -> Option<String> {
    // An OSC 7 remote host is authoritative immediately. The 20 Hz cache cleanup may not
    // have run yet, and an intervening split/archive must never revive its old local path.
    if remote {
        None
    } else {
        local.map(str::to_owned).or_else(cached)
    }
}

fn forget_restoration_cwd(entries: &mut Vec<(usize, Option<String>)>, owner: usize) {
    if let Some(index) = entries
        .iter()
        .position(|(candidate, _)| *candidate == owner)
    {
        entries.swap_remove(index);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RepeatKey {
    owner: usize,
    /// Physical key code in the low half, AppKit's device-independent modifier bits in
    /// the high half. This is lossless for `DeviceIndependentFlagsMask`, makes equality
    /// two scalar comparisons, and keeps the key at 16 rather than 24 bytes on macOS.
    event: u32,
}

impl RepeatKey {
    fn new(owner: usize, key_code: u16, modifiers: NSEventModifierFlags) -> Self {
        let modifiers = (modifiers & NSEventModifierFlags::DeviceIndependentFlagsMask).bits() >> 16;
        Self {
            owner,
            event: u32::from(key_code) | ((modifiers as u32) << 16),
        }
    }

    fn key_code(self) -> u16 {
        self.event as u16
    }
}

#[derive(Debug)]
struct RepeatText {
    key: RepeatKey,
    text: String,
}

#[derive(Debug)]
struct ActiveTextInput {
    key: RepeatKey,
    repeated: bool,
    started_composing: bool,
    committed: Option<String>,
}

#[derive(Default, Debug)]
struct TextInputState {
    active: Option<ActiveTextInput>,
    repeat: Option<RepeatText>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextInputDecision {
    Consumed,
    FallThrough,
    RepeatFallback,
}

impl TextInputState {
    fn begin(&mut self, key: RepeatKey, repeated: bool, composing: bool) {
        // A fresh physical press starts a new repeat series. A repeat with a different
        // key or modifier state is not a continuation either; fail closed rather than
        // replay text produced by a different layout/modifier combination.
        if !repeated || self.repeat.as_ref().is_none_or(|repeat| repeat.key != key) {
            self.repeat = None;
        }
        self.active = Some(ActiveTextInput {
            key,
            repeated,
            started_composing: composing,
            committed: None,
        });
    }

    fn note_callback(&mut self, owner: usize) {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.key.owner == owner)
        else {
            // One main-thread TLS can describe only one synchronous transaction. A
            // callback from another owner means reentrancy; neither cache is safe then.
            self.clear_all();
            return;
        };
        // `String::new` owns no heap allocation. It is both the callback marker used by
        // `finish` and a slot the real committed String can replace without copying.
        active.committed.get_or_insert_with(String::new);
    }

    fn note_commit(&mut self, owner: usize, text: String) {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.key.owner == owner)
        else {
            // Programmatic/asynchronous insertion cannot be attributed to a held key.
            self.clear_all();
            return;
        };
        if let Some(committed) = active.committed.as_mut() {
            if committed.is_empty() {
                *committed = text;
            } else {
                committed.push_str(&text);
            }
        } else {
            // `text_of` already owns this allocation. Move it into the repeat cache
            // instead of copying every ordinary key commit on the latency-sensitive path.
            active.committed = Some(text);
        }
    }

    fn note_composition(&mut self) {
        // Composition is never repeatable as cached plain text, regardless of which pane
        // delivered the callback. Clearing the single TLS transaction also makes the
        // enclosing keyDown finish as consumed.
        self.clear_all();
    }

    fn finish(&mut self, owner: usize, handled: bool, composing_after: bool) -> TextInputDecision {
        let Some(active) = self
            .active
            .take()
            .filter(|active| active.key.owner == owner)
        else {
            self.clear_all();
            return TextInputDecision::Consumed;
        };
        let callback = active.committed.is_some();
        let composing = active.started_composing || composing_after;

        if composing {
            self.clear_owner(owner);
        } else if callback {
            // `insertText:` is the authority for layout/IME output. Cache the exact
            // committed UTF-8, including multi-byte and multi-scalar text. An empty
            // callback invalidates an older value instead of making it replayable.
            self.repeat = active
                .committed
                .filter(|text| !text.is_empty())
                .map(|text| RepeatText {
                    key: active.key,
                    text,
                });
        }

        if callback || composing {
            TextInputDecision::Consumed
        } else if !handled {
            TextInputDecision::FallThrough
        } else if active.repeated
            && self
                .repeat
                .as_ref()
                .is_some_and(|repeat| repeat.key == active.key)
        {
            TextInputDecision::RepeatFallback
        } else {
            TextInputDecision::Consumed
        }
    }

    fn clear_key(&mut self, owner: usize, key_code: u16) {
        if self
            .repeat
            .as_ref()
            .is_some_and(|repeat| repeat.key.owner == owner && repeat.key.key_code() == key_code)
        {
            self.repeat = None;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.key.owner == owner && active.key.key_code() == key_code)
        {
            self.active = None;
        }
    }

    fn clear_owner(&mut self, owner: usize) {
        if self
            .repeat
            .as_ref()
            .is_some_and(|repeat| repeat.key.owner == owner)
        {
            self.repeat = None;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.key.owner == owner)
        {
            self.active = None;
        }
    }

    fn clear_all(&mut self) {
        self.repeat = None;
        self.active = None;
    }

    #[cfg(test)]
    fn repeat_text(&self) -> Option<&str> {
        self.repeat.as_ref().map(|repeat| repeat.text.as_str())
    }
}

struct PendingInitialSession {
    key: usize,
    view: Retained<TerminalView>,
    session: mt_gpu::PendingSession,
    tab_open_started: Option<std::time::Instant>,
}

#[cfg(debug_assertions)]
static INITIAL_SESSION_ADOPTION_CALLBACKS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn pending_session_key(view: &TerminalView) -> usize {
    std::ptr::from_ref(view).addr()
}

fn replace_pending_session(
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

fn adopt_initial_session_for_key(key: usize) {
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

fn pending_session_is_finished(view: &TerminalView) -> bool {
    let key = pending_session_key(view);
    PENDING_INITIAL_SESSIONS.with_borrow(|pending| {
        pending
            .iter()
            .find(|candidate| candidate.key == key)
            .is_some_and(|candidate| candidate.session.is_finished())
    })
}

fn has_pending_initial_session(view: &TerminalView) -> bool {
    let key = pending_session_key(view);
    PENDING_INITIAL_SESSIONS
        .with_borrow(|pending| pending.iter().any(|candidate| candidate.key == key))
}

fn take_pending_session(view: &TerminalView) -> Option<PendingInitialSession> {
    let key = pending_session_key(view);
    PENDING_INITIAL_SESSIONS.with_borrow_mut(|pending| {
        let index = pending.iter().position(|candidate| candidate.key == key)?;
        Some(pending.swap_remove(index))
    })
}

pub(super) struct EventGridLocation {
    pub(super) point: NSPoint,
    pub(super) cell: Option<(u16, u16)>,
    pub(super) pixel: Option<(u32, u32)>,
    pub(super) device: Option<[f64; 2]>,
}

pub(super) fn mouse_device_coordinates(x: f64, y: f64, bounds_height: f64, scale: f64) -> [f64; 2] {
    [x * scale, (bounds_height - y) * scale]
}

pub(super) fn rounded_grid_mouse_pixel(position: f64, origin: f64) -> Option<u32> {
    let pixel = (position - origin).round();
    (pixel.is_finite() && pixel >= 0.0 && pixel <= f64::from(u32::MAX)).then_some(pixel as u32)
}

/// Resolves the requested display-link range without touching AppKit.
///
/// Retirement ignores a user's steady-state frame cap because it owns at most three
/// tiny updates and must release the source promptly even when ordinary rendering is
/// intentionally capped at 1 Hz.
pub(super) fn display_link_frame_rate_range(
    panel: f32,
    frame_cap: Option<f32>,
    retiring: bool,
) -> (f32, f32, f32) {
    let refresh = if retiring {
        panel.min(60.0)
    } else {
        frame_cap.map_or(panel, |cap| cap.min(panel))
    };
    (30.0_f32.min(refresh), refresh, refresh)
}

impl TerminalView {
    fn forget_restoration_cwd(&self) {
        let owner = self.text_input_owner();
        RESTORATION_CWDS.with_borrow_mut(|entries| forget_restoration_cwd(entries, owner));
    }

    /// Font/interface-scale and layout changes can move the rectangles without changing
    /// input ownership. AppKit cannot observe renderer-only geometry changes.
    pub(super) fn invalidate_text_cursor_rects(&self) {
        self.ivars().text_cursor_policy.set(None);
        self.sync_text_cursor_rects();
    }

    /// Invalidates native cursor rectangles only on a real ownership transition.
    pub(super) fn sync_text_cursor_rects(&self) {
        let policy = {
            let renderer = self.ivars().renderer.borrow();
            text_cursor_policy(
                renderer.overlay_has_focus(),
                renderer.input_dock_active(),
                renderer.mouse_tracking_active(),
            )
        };
        if self.ivars().text_cursor_policy.replace(Some(policy)) == Some(policy) {
            return;
        }
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
        // `invalidateCursorRectsForView:` can immediately install the rebuilt I-beam
        // under the pointer. A live command-link hover has higher priority and does not
        // get another `set_link_cursor(true)` call until the pointer moves, so restore
        // its explicit cursor on this rare policy edge.
        if self.ivars().link_cursor.get() {
            NSCursor::pointingHandCursor().set();
        }
    }

    fn pointer_is_over_selectable_text(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        let in_window = window.convertPointFromScreen(NSEvent::mouseLocation());
        let local = self.convertPoint_fromView(in_window, None);
        if !rect_contains(self.bounds(), local) {
            return false;
        }
        let renderer = self.ivars().renderer.borrow();
        let policy = text_cursor_policy(
            renderer.overlay_has_focus(),
            renderer.input_dock_active(),
            renderer.mouse_tracking_active(),
        );
        text_cursor_contains(policy, renderer.layout(), self.device_point(local))
    }

    /// Asks the window for `mouseMoved:` while a panel is open, ⌘ is held, the child
    /// enabled DECSET 1003, or the header Settings button needs hover feedback.
    ///
    /// A window posts them to nobody by default, and for good reason: it is one event per
    /// pointer sample, on the main thread. The header gear intentionally keeps the stream
    /// enabled while a terminal window is alive, because its hover is the only visual
    /// feedback a button drawn by the Metal renderer can receive. The palette, ⌘-link
    /// affordance and mouse-reporting protocol continue to share that same stream.
    pub(super) fn sync_mouse_moved_events(&self) {
        let Some(window) = self.window() else { return };
        let panel = self.ivars().renderer.borrow().overlay_has_focus();
        // Asked of the system rather than tracked in an ivar: `flagsChanged:` reaches only
        // the pane holding the keyboard, and every pane in the window needs the answer.
        let armed = link_interaction_armed(NSEvent::modifierFlags_class(), window.isKeyWindow());
        let terminal_motion = self.ivars().renderer.borrow().tracks_mouse_motion();
        let wanted = wants_mouse_moved(panel, armed, terminal_motion, true);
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
        self.sync_text_cursor_rects();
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
    pub(super) fn sync_link_hover(&self, armed: bool, at: Option<NSPoint>) {
        let Some(window) = self.window() else { return };
        // Defensive at the operation boundary, not only at the callers. The Settings
        // button keeps mouse-move delivery alive for inactive windows, and a stale event
        // must clear the old underline rather than re-arm it behind another application.
        let armed = link_hover_operation_armed(
            armed,
            window.isKeyWindow(),
            self.ivars().renderer.borrow().overlay_has_focus(),
        );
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
        self.commit_link_hover_target(target);
    }

    /// The mouse-reporting path already resolved this pane's cell from its sole backing
    /// scale sample. Reusing it keeps 1016 from asking AppKit a second time when ⌘ is held.
    pub(super) fn sync_link_hover_cell(&self, armed: bool, cell: Option<(u16, u16)>) {
        let Some(window) = self.window() else { return };
        // The Settings button keeps mouse movement enabled for inactive windows. Match
        // `sync_link_hover`'s operation-boundary guard so that a stale program-mouse event
        // cannot claim the process-wide hover from a selected custom tab.
        let armed = link_hover_operation_armed(
            armed,
            window.isKeyWindow(),
            self.ivars().renderer.borrow().overlay_has_focus(),
        );
        let target = armed.then(|| (self.retain(), cell));
        self.commit_link_hover_target(target);
    }

    /// Commits an already-authorized pointer sample to the renderer and the process-wide
    /// owner registry. Both production coordinate paths meet here after their focus and
    /// overlay guard, so ownership and visual state cannot drift into separate policies.
    fn commit_link_hover_target(&self, target: LinkHoverTarget) -> bool {
        // One pointer, one underline. The pane that lit it is not always the pane that
        // sees ⌘ released, so the registry hands back whichever one still has a light on.
        if let Some(stale) =
            crate::app::claim_link_hover(self, target.as_ref().map(|(pane, _)| &**pane))
        {
            stale.clear_link_hover();
        }
        let Some((pane, cell)) = target else {
            return false;
        };
        let over_link = pane
            .ivars()
            .renderer
            .borrow_mut()
            .set_link_hover(cell, current_time());
        pane.set_link_cursor(over_link);
        over_link
    }

    /// Puts this pane's hover out, wherever the pointer has gone.
    pub(super) fn clear_link_hover(&self) {
        self.ivars()
            .renderer
            .borrow_mut()
            .set_link_hover(None, current_time());
        self.set_link_cursor(false);
    }

    /// Exercises the hidden-tab race through the post-guard production hover core.
    ///
    /// The custom AppKit harness uses `Prohibited` activation so its offscreen windows can
    /// never become key. The guard itself therefore has a complete pure truth-table test;
    /// this probe starts immediately after that guard, resolves a real renderer link,
    /// runs the hidden tab's exact 20 Hz maintenance call, then clears through the owning
    /// custom tab. The three results are: acquired, survived the foreign pump, cleared by owner.
    #[doc(hidden)]
    pub fn native_tab_link_hover_probe_for_test(
        &self,
        hidden: &TerminalView,
        cell: (u16, u16),
    ) -> [bool; 3] {
        let acquired = self.commit_link_hover_target(Some((self.retain(), Some(cell))));
        hidden.sync_mouse_moved_events();
        let survived = self.ivars().link_cursor.get();
        self.commit_link_hover_target(None);
        [acquired, survived, !self.ivars().link_cursor.get()]
    }

    /// The pointing-hand cursor, set only when it changes.
    fn set_link_cursor(&self, over_link: bool) {
        if self.ivars().link_cursor.replace(over_link) == over_link {
            return;
        }
        if over_link {
            NSCursor::pointingHandCursor().set();
        } else if self.pointer_is_over_selectable_text() {
            NSCursor::IBeamCursor().set();
        } else {
            NSCursor::arrowCursor().set();
        }
    }

    pub(super) fn device_point(&self, point: NSPoint) -> [f64; 2] {
        let scale = self
            .window()
            .map_or(2.0, |window| window.backingScaleFactor());
        mouse_device_coordinates(point.x, point.y, self.bounds().size.height, scale)
    }

    pub(super) fn event_grid_location(&self, event: &NSEvent) -> EventGridLocation {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        if !self.ivars().renderer.borrow().mouse_reports_pixels() {
            return EventGridLocation {
                point,
                cell: self.cell_at(point),
                pixel: None,
                device: None,
            };
        }

        // The 1016 path asks AppKit for the scale once, then reuses the device point for
        // both the existing cell hit test and the grid-relative pixel coordinate. The
        // overwhelmingly common non-1016 path above retains the old single-query shape.
        let bounds = self.bounds();
        let scale = self
            .window()
            .map_or(2.0, |window| window.backingScaleFactor());
        let device = mouse_device_coordinates(point.x, point.y, bounds.size.height, scale);
        let renderer = self.ivars().renderer.borrow();
        let cell = renderer.grid_cell_at(device[0], device[1]);
        let pixel = cell.and_then(|_| {
            Some((
                rounded_grid_mouse_pixel(device[0], renderer.layout().pad_x)?,
                rounded_grid_mouse_pixel(device[1], renderer.layout().pad_y)?,
            ))
        });
        EventGridLocation {
            point,
            cell,
            pixel,
            device: Some(device),
        }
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
    pub(super) fn report_button(&self, event: &NSEvent, kind: MouseEvent) {
        let iv = self.ivars();
        let button = button_of(event);
        let owed = if kind == MouseEvent::Release {
            let owed = iv.release_owed.borrow_mut().take_owed(button);
            // A context menu or local gesture can begin while the child does not own the mouse,
            // then see reporting enabled before mouse-up. Never synthesize the unmatched release.
            let Some(owed) = owed else { return };
            Some(owed)
        } else if kind == MouseEvent::Drag && !iv.release_owed.borrow().is_owed(button) {
            // The same ownership rule applies to a drag: only a press actually reported to the
            // child can begin one. Motion without a button remains on the separate Motion path.
            return;
        } else {
            None
        };
        let location = self.event_grid_location(event);
        if let Some(cell) = release_report_cell(location.cell, owed) {
            let reported = iv.renderer.borrow_mut().report_mouse(
                kind,
                button,
                cell,
                location.pixel,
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
    pub(super) fn sync_option_policy(&self) {
        // A source/settings transition can change the text produced by the same physical
        // key. Never carry a repeat commit across that boundary.
        self.clear_text_input_repeat();
        let us_layout = self
            .inputContext()
            .and_then(|context| context.selectedKeyboardInputSource())
            // A view can briefly have no input context while it is being attached to a
            // window. Keep the historical policy for that transient state; the input
            // source notification (and `viewDidMoveToWindow`) resolves it afterwards.
            .is_none_or(|source| is_us_input_source_id(&source.to_string()));
        let ascii_shortcut_layout = MainThreadMarker::new()
            .map(crate::keyboard_layout::uses_ascii_letters)
            .unwrap_or(true);
        let settings = mt_gpu::settings_store::shared();
        let settings = settings.borrow();
        let left =
            mt_core::settings::MacosOptionMode::parse(&settings.get(mt_core::Field::LeftOption));
        let right =
            mt_core::settings::MacosOptionMode::parse(&settings.get(mt_core::Field::RightOption));
        let iv = self.ivars();
        iv.ascii_shortcut_layout.set(ascii_shortcut_layout);
        iv.left_option_mode
            .set(effective_option_mode(left, us_layout));
        iv.right_option_mode
            .set(effective_option_mode(right, us_layout));
    }

    /// The common case is two cell reads. CoreGraphics is queried only when the user
    /// deliberately configured the left and right Option keys differently.
    pub(super) fn option_mode_for_event(&self, event: &NSEvent) -> EffectiveOptionMode {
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
    pub(super) fn route_through_input_method(
        &self,
        event: &NSEvent,
        option_mode: EffectiveOptionMode,
    ) -> bool {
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
        let repeat_key = self.begin_text_input_dispatch(event, composing);
        let handled = context.handleEvent(event);
        let composing_after = !self.ivars().marked_text.borrow().is_empty();
        match self.finish_text_input_dispatch(repeat_key.owner, handled, composing_after) {
            TextInputDecision::Consumed => true,
            TextInputDecision::FallThrough => false,
            TextInputDecision::RepeatFallback => {
                self.send_repeat_fallback(repeat_key, event.timestamp());
                true
            }
        }
    }

    fn text_input_owner(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    fn repeat_key(&self, event: &NSEvent) -> RepeatKey {
        RepeatKey::new(
            self.text_input_owner(),
            event.keyCode(),
            event.modifierFlags(),
        )
    }

    fn begin_text_input_dispatch(&self, event: &NSEvent, composing: bool) -> RepeatKey {
        let key = self.repeat_key(event);
        TEXT_INPUT_STATE.with_borrow_mut(|state| state.begin(key, event.isARepeat(), composing));
        key
    }

    pub(super) fn note_text_input_commit(&self, text: String) {
        let owner = self.text_input_owner();
        TEXT_INPUT_STATE.with_borrow_mut(|state| state.note_commit(owner, text));
    }

    pub(super) fn note_text_input_callback(&self) {
        let owner = self.text_input_owner();
        TEXT_INPUT_STATE.with_borrow_mut(|state| state.note_callback(owner));
    }

    pub(super) fn note_text_input_composition(&self) {
        TEXT_INPUT_STATE.with_borrow_mut(TextInputState::note_composition);
    }

    fn finish_text_input_dispatch(
        &self,
        owner: usize,
        handled: bool,
        composing_after: bool,
    ) -> TextInputDecision {
        TEXT_INPUT_STATE.with_borrow_mut(|state| state.finish(owner, handled, composing_after))
    }

    fn send_repeat_fallback(&self, key: RepeatKey, event_timestamp: f64) {
        let result = TEXT_INPUT_STATE.with_borrow(|state| {
            // `finish` matched this cache synchronously. Recheck the already-packed key
            // without querying AppKit again, so even an unexpected lifecycle callback
            // while obtaining the timestamp can only make the fallback fail closed.
            state
                .repeat
                .as_ref()
                .filter(|repeat| repeat.key == key)
                .map(|repeat| self.write_text_input(&repeat.text, event_timestamp))
        });
        if let Some((accepted, audible)) = result {
            self.finish_text_input_write(accepted, audible);
        }
    }

    pub(super) fn clear_text_input_repeat_key(&self, key_code: u16) {
        let owner = self.text_input_owner();
        TEXT_INPUT_STATE.with_borrow_mut(|state| state.clear_key(owner, key_code));
    }

    pub(super) fn clear_text_input_repeat(&self) {
        let owner = self.text_input_owner();
        TEXT_INPUT_STATE.with_borrow_mut(|state| state.clear_owner(owner));
    }

    /// The non-reentrant half of a text send. In particular, this is safe while the
    /// repeat cache is borrowed: it touches only Rust renderer/PTY state. AppKit calls
    /// stay in `finish_text_input_write`, after every `RefCell` borrow has been released.
    pub(super) fn write_text_input(&self, text: &str, event_timestamp: f64) -> (bool, bool) {
        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        let accepted = renderer.send_input_event(text.as_bytes(), event_timestamp, now, false);
        let audible = input_loss_is_audible(accepted, renderer.child_exited());
        (accepted, audible)
    }

    pub(super) fn finish_text_input_write(&self, accepted: bool, audible: bool) {
        if accepted {
            self.schedule_input_echo_poll();
        }
        if audible {
            objc2_app_kit::NSBeep();
        }
    }

    pub(super) fn on_key(&self, event: &NSEvent, option_mode: EffectiveOptionMode) {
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
        let layout_uses_ascii_letters = self.ivars().ascii_shortcut_layout.get();
        let shortcut = keys::shortcut_ascii_for_layout(key_code, &chars, layout_uses_ascii_letters);

        // `⌘K` clears the screen and the scrollback, the way every terminal binds it.
        // Straight through rather than via the palette: §6.3's second-`⏎` guards a row
        // that can be landed on by accident, and a chord is not an accident.
        if mods.command && !mods.control && !mods.option && !mods.shift && shortcut == Some('k') {
            self.ivars()
                .renderer
                .borrow_mut()
                .clear_screen(current_time());
            return;
        }

        // `⌘+`/`⌘=`, `⌘-` and `⌘0` grow, shrink and reset the grid font — every browser's
        // and terminal's binding. Not a palette action: nothing else in this app reaches
        // font size, so there is no toggle here to guard.
        if let Some(chord) =
            font_size_chord_for_layout(key_code, &chars, mods, layout_uses_ascii_letters)
        {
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
            let kind = if mods.shift && shortcut == Some('p') {
                Some(mt_gpu::OverlayKind::Palette)
            } else if !mods.shift && shortcut == Some('f') {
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
            && shortcut == Some('v')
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

        // The three selection actions macOS terminal users arrive with. They act on the
        // terminal buffer, so the open overlay above gets first refusal; otherwise ⌘A in
        // the find field would unexpectedly select the session behind it.
        if mods.command && !mods.control && !mods.option && !mods.shift {
            if shortcut == Some('a') {
                self.select_all_buffer();
                return;
            }
            if shortcut == Some('j') {
                self.scroll_to_selection();
                return;
            }
            if shortcut == Some('e') {
                self.search_selection();
                return;
            }
        }

        // ⌘G / ⇧⌘G walk the matches. Handled before the palette check below so the
        // shifted form is not read as a plain ⌘G with a stray modifier.
        if mods.command && !mods.control && !mods.option && shortcut == Some('g') {
            self.step_match(if mods.shift { -1 } else { 1 });
            return;
        }

        // iTerm2's pair: `⌘D` opens on the right and `⌘⇧D` opens below. The order is the
        // same on both axes, so session creation and view-tree ownership stay on one path.
        if let Some(axis) = split_chord(key_code, &chars, mods) {
            self.split_terminal(axis, SplitSide::After);
            return;
        }

        // Split Left and Split Up have no chord; the File menu is where they live.

        // No `⌘T` arm. New Tab is a File menu item with its own target and this chord as
        // its key equivalent; the claim in `performKeyEquivalent:` went with this arm, so
        // the menu item is what runs. Measured through `NSApp.sendEvent:`: one press, one
        // tab.
        if mods.command && mods.shift && !mods.control && !mods.option && shortcut == Some(']') {
            if let Some(window) = self.window() {
                let _ = crate::window_background::select_tab_relative(&window, 1);
            }
            return;
        }

        if mods.command && mods.shift && !mods.control && !mods.option && shortcut == Some('[') {
            if let Some(window) = self.window() {
                let _ = crate::window_background::select_tab_relative(&window, -1);
            }
            return;
        }

        // `⌘1`…`⌘9`, the tab by position. Above `tab_step` rather than below it only
        // because they are the same family; the two cannot both match.
        if let Some(target) = goto_tab(key_code, &chars, mods) {
            self.select_tab(target);
            return;
        }

        // `⌃⇥` and `⌃⇧⇥` do the same as the two chords above — Warp's pairing beside the
        // macOS one, not instead of it. See `tab_step` for what claiming them costs a TUI.
        if let Some(step) = tab_step(key_code, mods) {
            if let Some(window) = self.window() {
                let _ = crate::window_background::select_tab_relative(&window, step);
            }
            return;
        }

        // `⌘]` and `⌘[` move between panes, the way `⌘⇧]` and `⌘⇧[` above move between
        // tabs. iTerm2's pairing, and the one this app committed to the moment it gave the
        // shifted brackets to tabs. Cyclic rather than directional; `⌘⌥` and an arrow is
        // the directional family on either split axis.
        if mods.command
            && !mods.control
            && !mods.option
            && !mods.shift
            && matches!(shortcut, Some(']' | '['))
        {
            self.focus_pane(if shortcut == Some(']') { 1 } else { -1 });
            return;
        }

        // `⌘⌥` and an arrow move the keyboard by direction, next to the cyclic pair above
        // rather than instead of it. Before the encoding path below: `⌘⌥←` used to pass
        // `is_command_editing_shortcut` and reach the child as Ctrl-A.
        if let Some(direction) = focus_direction(key_code, mods) {
            self.focus_pane_toward(direction);
            return;
        }

        // Warp-style acceptance without taking editing away from ZLE: the renderer sends
        // only the missing suffix as ordinary input. Modified Right, an active dock
        // selection, shell-owned ghost text and every non-dock surface fall through.
        if native_suggestion_accept_chord(key_code, mods)
            && self
                .ivars()
                .renderer
                .borrow_mut()
                .accept_native_suggestion(current_time())
        {
            return;
        }

        // Once the terminal grid has a selection, plain Shift+Arrow belongs to that
        // selection exactly as it does in native text views. Ask the renderer rather
        // than querying selected text (which would allocate): `false` leaves the existing
        // dock/PTY route untouched when there is no grid selection.
        if let Some(movement) = grid_selection_arrow(key_code, mods)
            && self
                .ivars()
                .renderer
                .borrow_mut()
                .move_selection_head(movement, current_time())
        {
            return;
        }

        // Shift adds a local selection to the dock's ordinary cursor movement. The
        // renderer arms a stable anchor, then the encoder below sends the *unshifted*
        // equivalent to the child. Its next edit-line report moves both the real caret
        // and the selection head, so ZLE/readline remains the authority on word motion.
        let dock_selection_arrow = if dock_selection_arrow(key_code, mods) {
            let now = current_time();
            self.ivars()
                .renderer
                .borrow_mut()
                .begin_dock_keyboard_selection(now)
        } else {
            false
        };

        // Any unshifted caret/history movement ends the dock selection immediately rather
        // than waiting for a text report (cursor movement may not change the text, and a
        // duplicate history entry need not either). App-level navigation returned above.
        if !mods.shift
            && matches!(
                key_code,
                keys::vk::LEFT
                    | keys::vk::RIGHT
                    | keys::vk::UP
                    | keys::vk::DOWN
                    | keys::vk::HOME
                    | keys::vk::END
            )
        {
            self.ivars()
                .renderer
                .borrow_mut()
                .clear_dock_selection(current_time());
        }

        // No `⌘F` arm here. The overlay toggle above claims it, unshifted; this one
        // took *any* shift state and opened the legacy search field, so `⌘⇧F` fell past
        // the toggle and landed on a second input surface nothing documented.

        // The binding and the palette's `copy selection` are the same call — the palette
        // is a second way to reach an action, never a second implementation of it.
        match clipboard_chord(shortcut, mods) {
            Some(ClipboardChord::Copy) => {
                self.copy_selection();
                return;
            }
            Some(ClipboardChord::Paste) => {
                self.paste_clipboard();
                return;
            }
            None => {}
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

        if is_maximize_chord(key_code, mods) {
            self.toggle_maximized();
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

        // The dock is an editable shell-reported surface, unlike a terminal-buffer
        // selection. Any physical backward/forward deletion removes its non-empty range
        // in one private ZLE operation. Empty keyboard anchors, grid selections, TUIs and
        // stale reports return `None` and retain the ordinary terminal encoding below.
        let text_deletion = keys::is_text_deletion(key_code, mods);
        if text_deletion {
            let now = current_time();
            let mut renderer = self.ivars().renderer.borrow_mut();
            if let Some(accepted) = renderer.delete_dock_selection(event.timestamp(), now) {
                let audible = input_loss_is_audible(accepted, renderer.child_exited());
                drop(renderer);
                if accepted {
                    self.schedule_input_echo_poll();
                }
                if audible {
                    objc2_app_kit::NSBeep();
                }
                return;
            }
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
        let terminal_mods = dock_selection_terminal_modifiers(
            terminal_modifiers(mods, option_mode, key_code),
            dock_selection_arrow,
        );
        let native_chars;
        let encoded_chars = if mods.option && !terminal_mods.option {
            native_chars = event
                .characters()
                .map(|s| s.to_string())
                .unwrap_or_default();
            native_chars.as_str()
        } else {
            chars.as_str()
        };
        let Some(bytes) = keys::encode_with_keyboard_layout(
            key_code,
            encoded_chars,
            terminal_mods,
            application_cursor,
            application_keypad,
            newline_mode,
            keys::KeyboardContext {
                protocol: keyboard,
                layout_uses_ascii_letters,
            },
        ) else {
            return;
        };

        let now = current_time();
        let mut renderer = self.ivars().renderer.borrow_mut();
        let accepted = if dock_selection_arrow {
            renderer.send_dock_selection_input(&bytes, now, text_deletion)
        } else {
            renderer.send_input_event(&bytes, event.timestamp(), now, text_deletion)
        };
        let audible = input_loss_is_audible(accepted, renderer.child_exited());
        drop(renderer);
        if accepted {
            self.schedule_input_echo_poll();
        }
        if audible {
            objc2_app_kit::NSBeep();
        }
    }

    /// Polls a just-written PTY at sub-frame cadence for the common local-echo path.
    /// The poll is bounded (4 ms total) and exists only while a key is awaiting output;
    /// an idle terminal retains the ordinary zero-timer display/model pumps.
    pub(super) fn schedule_input_echo_poll(&self) {
        let iv = self.ivars();
        iv.input_poll_attempts.set(8);
        if iv.input_poll_armed.replace(true) {
            return;
        }
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(pollInputEcho),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.0005f64,
            ];
        }
    }

    pub(super) fn on_input_echo_poll(&self) {
        let iv = self.ivars();
        iv.input_poll_armed.set(false);
        if iv.input_poll_attempts.get() == 0 {
            return;
        }
        if self.window().is_none() {
            iv.input_poll_attempts.set(0);
            return;
        }

        let now = current_time();
        let changed = iv.renderer.borrow_mut().poll_session(now);
        if changed {
            // The Metal display link owns drawable acquisition. Leave the dirty frame for
            // its next VSync callback instead of risking a main-thread wait here.
            iv.input_poll_attempts.set(0);
            self.sync_mouse_moved_events();
            self.sync_window_title();
            return;
        }

        let remaining = iv.input_poll_attempts.get().saturating_sub(1);
        iv.input_poll_attempts.set(remaining);
        if remaining > 0 {
            self.schedule_input_echo_poll();
            // `schedule_input_echo_poll` refreshes the budget for a genuinely new key;
            // restore this callback's bounded remainder for a retry of the same key.
            iv.input_poll_attempts.set(remaining);
        }
    }

    pub(super) fn select_all_buffer(&self) {
        self.ivars()
            .renderer
            .borrow_mut()
            .select_all(current_time());
    }

    pub(super) fn scroll_to_selection(&self) {
        self.ivars()
            .renderer
            .borrow_mut()
            .scroll_to_selection(current_time());
    }

    pub(super) fn search_selection(&self) {
        let opened = self
            .ivars()
            .renderer
            .borrow_mut()
            .search_selection(current_time());
        if opened {
            self.sync_mouse_moved_events();
        }
    }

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
            if take_pending_session(self).is_some() {
                eprintln!("mt-shell: replaced an unfinished initial session");
            }
            self.finish_pending_initial_session(pending, tab_open_started);
            return true;
        }
        let key = pending_session_key(self);
        pending.on_ready_main(move || adopt_initial_session_for_key(key));
        if replace_pending_session(self, pending, tab_open_started).is_some() {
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
            take_pending_session(self);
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

    fn finish_pending_initial_session(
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

    fn prepare_session_start(&self) {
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

    /// A presentation-independent main-runloop pump. CADisplayLink stops when a window
    /// is fully offscreen; without this, a hidden `yes` fills the bounded queue and
    /// blocks the child indefinitely. At 20 Hz the worst-case parser budget is 4% of
    /// one core under a flood, and an idle tick is just a lock/atomic check.
    pub(super) fn start_model_pump(&self) {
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

    pub(super) fn on_model_pump(&self) {
        // A delayed selector retains its target. Stop the chain as soon as the view is
        // detached so a closed terminal can deallocate and drop its Session/PTY.
        if !self.ivars().model_pump_started.get() || self.window().is_none() {
            self.ivars().model_pump_started.set(false);
            return;
        }
        self.cancel_expired_suspended_retirement();
        // Most panes already own a Session, so avoid the TLS registry lookup on their
        // permanent 20 Hz path. A pending first session has no model to poll yet: this
        // temporary pump exists only to enforce hidden retirement's deadline and must
        // stop instead of advancing UI/settings/title work forever while a worker stalls.
        let initial_session_pending = !self.ivars().renderer.borrow().startup_session_attached()
            && has_pending_initial_session(self);
        if initial_session_pending {
            #[cfg(debug_assertions)]
            self.ivars().pending_retirement_pump_callbacks.set(
                self.ivars()
                    .pending_retirement_pump_callbacks
                    .get()
                    .saturating_add(1),
            );
            if self.ivars().drawable_retirement.get().active() {
                self.schedule_model_pump();
            } else {
                self.ivars().model_pump_started.set(false);
            }
            return;
        }
        // The pane count is read before the borrow: `panes_in_tab` walks the view tree,
        // and doing that with the renderer borrowed is how this file has re-entered itself
        // before.
        let tab_context = crate::window_background::tab_pump_context(self);
        let selected_tab = tab_context.is_none_or(|context| context.selected);
        let pane_count = tab_context.map_or(1, |context| context.pane_count);
        let owns_caret = selected_tab && tab_pane_owns_caret(true, self.is_key_pane(), pane_count);
        let terminal_window_key = self.terminal_window_is_key();
        let terminal_focused = owns_caret && terminal_window_key;
        let rang;
        let opacity;
        let settings_changed;
        let restoration_cwd_changed;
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
            restoration_cwd_changed = if crate::app::window_restoration_enabled() {
                let remote = renderer.has_remote_session_cwd();
                let owner = self.text_input_owner();
                // Keep the session's string borrowed through the comparison. The cache
                // allocates only for a real directory transition, never on the 20 Hz
                // unchanged path covered by `unchanged_restoration_cwd_check_is_allocation_free`.
                RESTORATION_CWDS.with_borrow_mut(|entries| {
                    update_restoration_cwd(entries, owner, renderer.session_cwd(), remote)
                })
            } else {
                false
            };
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
        if restoration_cwd_changed && let Some(window) = self.window() {
            crate::app::invalidate_window_restoration(&window);
        }
        // PTY output may have toggled DECSET 1003 in this pump.
        self.sync_mouse_moved_events();
        self.sync_window_title_resolved(tab_context);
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
        self.start_display_link_with_pause(None);
    }

    fn start_display_link_with_pause(&self, paused: Option<bool>) {
        let iv = self.ivars();
        if iv.link.borrow().is_some() || self.window().is_none() {
            return;
        }
        let layer = iv.layer.borrow().clone();
        let link = CAMetalDisplayLink::initWithMetalLayer(CAMetalDisplayLink::alloc(), &layer);
        let delegate: &ProtocolObject<dyn CAMetalDisplayLinkDelegate> =
            ProtocolObject::from_ref(self);
        link.setDelegate(Some(delegate));
        // One frame gives this lightweight renderer the lowest input-to-photon latency;
        // Apple only permits 1.0 or 2.0 here.
        link.setPreferredFrameLatency(1.0);

        // The generic CADisplayLink used by the regression settled at 60 Hz on this
        // MacBook's ProMotion panel even when its range requested 120. The Metal-specific
        // link follows the layer's display and supplies the drawable without a competing
        // synchronous nextDrawable call on the main thread.
        //
        // A custom tab can already be unselected when its link is first installed (or
        // reinstalled after a display wake). Pause before registering the source: a
        // CAMetalDisplayLink prepares its update's drawable before the delegate callback,
        // so the callback's `drawable_suspended` guard is too late to keep a hidden layer
        // from waiting for a drawable on this main run loop.
        let next_source_generation = iv.display_link_generation.get().wrapping_add(1).max(1);
        iv.display_link_generation.set(next_source_generation);
        if iv.drawable_retirement.get().active() {
            iv.drawable_retirement.set(
                iv.drawable_retirement
                    .get()
                    .retarget(next_source_generation),
            );
        }
        link.setPaused(
            !iv.drawable_retirement.get().active()
                && paused.unwrap_or_else(|| iv.drawable_suspended.get()),
        );
        *iv.link.borrow_mut() = Some(link.clone());
        iv.display_link_display
            .set(self.window_display_id().unwrap_or_default());
        self.sync_frame_rate_range();
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
    }

    /// The stable CoreGraphics identifier behind the pane's current `NSScreen`.
    ///
    /// Window object identity is insufficient here: AppKit may vend replacement
    /// `NSScreen` objects after display reconfiguration even when the physical display did
    /// not change. `NSScreenNumber` is the display ID used by Core Animation's display
    /// routing and therefore the identity relevant to `CAMetalDisplayLink`.
    fn window_display_id(&self) -> Option<u32> {
        #[cfg(debug_assertions)]
        if let Some(display) = self.ivars().window_display_override.get() {
            return Some(display);
        }
        let screen = self.window()?.screen()?;
        // `deviceDescription` is an AppKit dictionary whose documented
        // `NSScreenNumber` value is an NSNumber carrying the CGDirectDisplayID. These
        // selectors are available with NSScreen itself; spelling them here avoids pulling
        // the broad NSGraphics binding surface into this crate.
        let description: Retained<AnyObject> = unsafe { msg_send![&*screen, deviceDescription] };
        let key = objc2_foundation::ns_string!("NSScreenNumber");
        let number: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*description, objectForKey: key] };
        number.map(|number| unsafe { msg_send![&*number, unsignedIntValue] })
    }

    /// Rebinds only when the pane crossed a real display boundary.
    ///
    /// `viewDidMoveToWindow` also fires for temporary removal, same-window pane surgery,
    /// and repeated attachment callbacks. A missing destination screen is not a boundary;
    /// the later attachment/screen notification will resolve it. This keeps those common
    /// edges from resetting a healthy presentation clock.
    pub(super) fn rebind_display_link_if_display_changed(&self) {
        if self.ivars().link.borrow().is_none() {
            return;
        }
        let current = self.window_display_id();
        if current.is_some_and(|display| display != self.ivars().display_link_display.get()) {
            self.rebind_display_link();
        }
    }

    /// Replaces a presentation clock whose layer-to-display binding may be stale.
    ///
    /// `CAMetalDisplayLink` chooses its display when it is initialized and has no API for
    /// changing that binding. A window can move to another display, and all displays can
    /// disappear while macOS sleeps them. Reusing the old object after either boundary can
    /// leave the model pump alive while presentation receives no more callbacks.
    pub(super) fn rebind_display_link(&self) {
        let iv = self.ivars();
        let Some(link) = iv.link.borrow_mut().take() else {
            return;
        };
        let was_paused = link.isPaused();

        let now = current_time();
        // The next update uses this same Core Animation clock. Without resetting the
        // boundary, an hour of display sleep is reported as one hour-long frame even
        // though no display existed on which a frame could have been late.
        iv.last_timestamp.set(now);
        iv.renderer.borrow_mut().pacer.wake_once(now);
        #[cfg(debug_assertions)]
        iv.display_link_rebinds
            .set(iv.display_link_rebinds.get() + 1);
        // Keep the layer continuously registered: add the replacement before invalidating
        // the old source. There is no run-loop turn between these calls, so only the new
        // link can request a drawable. Removing the sole link first makes a later link on
        // the same CAMetalLayer intermittently silent after repeated rebinds.
        self.start_display_link_with_pause(Some(was_paused));
        link.invalidate();
    }

    /// Asks the link for the rate of the display the window is actually on.
    ///
    /// Re-applied whenever the window changes screen: a laptop docked to a 60 Hz panel
    /// and then undocked onto its own 120 Hz one would otherwise stay capped at the
    /// rate it saw at startup, which is the wrong half of the difference to keep.
    pub(super) fn sync_frame_rate_range(&self) {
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
        if self.ivars().drawable_retirement.get().active() {
            let (minimum, maximum, preferred) = display_link_frame_rate_range(panel, None, true);
            link.setPreferredFrameRateRange(CAFrameRateRange {
                minimum,
                maximum,
                preferred,
            });
            return;
        }
        // §8's Frame cap: `display` follows the panel, which is the default; a number
        // asks for that rate and never for more than the panel can give.
        let frame_cap = self.ivars().renderer.borrow().frame_cap;
        let (minimum, maximum, preferred) = display_link_frame_rate_range(panel, frame_cap, false);
        let refresh = preferred;
        link.setPreferredFrameRateRange(CAFrameRateRange {
            minimum,
            maximum,
            preferred,
        });
        if self.ivars().last_refresh.replace(refresh) != refresh {
            eprintln!("mt-shell: display link asking for up to {refresh} Hz");
        }
    }

    /// Posts real `NSEvent`s through NSApp for the opt-in latency harness. The event is
    /// targeted by window number and enters the same `keyDown:`/text-input path as a
    /// hardware key; only its creation is synthetic. One event at a time (60 ms apart)
    /// keeps shell echo and drawable presentation correlation unambiguous.
    fn arm_latency_probe_autorun(&self) {
        let keys = *LATENCY_AUTORUN_KEYS.get_or_init(|| {
            std::env::var_os("MT_INPUT_LATENCY_AUTORUN")?;
            let samples = std::env::var("MT_INPUT_LATENCY_SAMPLES")
                .ok()?
                .parse::<usize>()
                .ok()?;
            let warmup = std::env::var("MT_INPUT_LATENCY_WARMUP")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(10);
            // Valid presentation callbacks stop the driver immediately. The bounded
            // reserve lets it recover from dropped frames, contended writes, or one
            // timed-out callback without typing forever when the environment is broken.
            Some(samples.saturating_add(warmup).saturating_add(64))
        });
        let Some(keys) = keys else { return };
        if mt_core::latency::report_complete() {
            return;
        }
        if !self.ivars().renderer.borrow().shell_reached_prompt() {
            return;
        }
        if latency_autorun_editing() {
            let Some(window) = self.window() else { return };
            // The task-manager regression is meaningful only after its first tab is hidden
            // and this second prompt owns input. This also prevents a fast first shell from
            // stealing the process-global latency driver before the second tab is created.
            if crate::window_background::tab_count(&window) < 2
                || !crate::window_background::is_selected_tab_view(self)
            {
                return;
            }
        }
        let posted = LATENCY_AUTORUN_POSTED.with(Cell::get);
        if posted >= keys || self.ivars().latency_autorun_armed.replace(true) {
            return;
        }
        unsafe {
            let _: () = msg_send![
                self,
                performSelector: sel!(postLatencyProbeKey),
                withObject: std::ptr::null::<AnyObject>(),
                afterDelay: 0.005f64,
            ];
        }
    }

    pub(super) fn on_latency_probe_key_timer(&self) {
        self.ivars().latency_autorun_armed.set(false);
        let Some(keys) = *LATENCY_AUTORUN_KEYS.get().unwrap_or(&None) else {
            return;
        };
        if mt_core::latency::report_complete() {
            return;
        }
        let posted = LATENCY_AUTORUN_POSTED.with(Cell::get);
        if posted >= keys {
            return;
        }
        if latency_autorun_editing()
            && self
                .ivars()
                .renderer
                .borrow()
                .input_dock_has_suggestion_for_test()
        {
            LATENCY_AUTORUN_SUGGESTIONS_SEEN
                .set(LATENCY_AUTORUN_SUGGESTIONS_SEEN.get().saturating_add(1));
        }
        let host_now = current_time();
        let Some(window) = self.window() else { return };
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let probe_event = latency_autorun_event(posted, latency_autorun_editing());
        let text = NSString::from_str(probe_event.characters);
        let Some(event) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::ZERO,
            NSEventModifierFlags::empty(),
            host_now,
            window.windowNumber(),
            None,
            &text,
            &text,
            false,
            probe_event.key_code,
        ) else {
            return;
        };
        // Dispatch through NSApplication synchronously. A posted synthetic event does
        // not wake `nextEventMatchingMask:` like HID input does and therefore charged
        // the probe an artificial 1-2 display intervals before `keyDown:`.
        NSApplication::sharedApplication(mtm).sendEvent(&event);
        LATENCY_AUTORUN_POSTED.set(posted + 1);
        if probe_event.deletion {
            LATENCY_AUTORUN_DELETIONS.set(LATENCY_AUTORUN_DELETIONS.get().saturating_add(1));
        }
        if posted + 1 < keys
            && !mt_core::latency::report_complete()
            && !self.ivars().latency_autorun_armed.replace(true)
        {
            let delay = *LATENCY_AUTORUN_DELAY_SECONDS.get_or_init(|| {
                latency_autorun_delay_seconds(
                    std::env::var("MT_INPUT_LATENCY_AUTORUN_INTERVAL_MS")
                        .ok()
                        .as_deref(),
                )
            });
            unsafe {
                let _: () = msg_send![
                    self,
                    performSelector: sel!(postLatencyProbeKey),
                    withObject: std::ptr::null::<AnyObject>(),
                    afterDelay: delay,
                ];
            }
        }
    }

    pub(super) fn observe_window(&self) {
        let center = NSNotificationCenter::defaultCenter();
        let workspace = NSWorkspace::sharedWorkspace();
        // `viewDidMoveToWindow` can fire more than once. Selector registrations stack,
        // so clear the previous window's notifications before observing the new one.
        unsafe {
            center.removeObserver(self.as_ref());
            workspace.notificationCenter().removeObserver(self.as_ref());
        };
        self.stop_observing_content_layout();
        let Some(window) = self.window() else { return };
        let key = NSString::from_str("contentLayoutRect");
        unsafe {
            let _: () = msg_send![
                &*window,
                addObserver: self,
                forKeyPath: &*key,
                options: 0usize,
                context: content_layout_context()
            ];
        }
        *self.ivars().observed_layout_window.borrow_mut() = Some(Weak::from(&window));
        let names = [
            "NSWindowDidBecomeKeyNotification",
            "NSWindowDidResignKeyNotification",
            "NSWindowDidChangeOcclusionStateNotification",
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
                sel!(windowScreenChanged:),
                Some(NSWindowDidChangeScreenNotification),
                Some(&window),
            );
            center.addObserver_selector_name_object(
                self.as_ref(),
                sel!(keyboardInputSourceChanged:),
                Some(NSTextInputContextKeyboardSelectionDidChangeNotification),
                None,
            );
            // Apple delivers screen sleep/wake through NSWorkspace's dedicated centre,
            // not NSNotificationCenter.default. Recreate the layer-bound display link on
            // wake even when the window stayed on the same physical panel.
            workspace
                .notificationCenter()
                .addObserver_selector_name_object(
                    self.as_ref(),
                    sel!(screensDidWake:),
                    Some(NSWorkspaceScreensDidWakeNotification),
                    None,
                );
        }
        self.sync_option_policy();
        self.sync_window_state();
    }

    fn stop_observing_content_layout(&self) {
        let previous = self.ivars().observed_layout_window.borrow_mut().take();
        let Some(window) = previous.and_then(|window| window.load()) else {
            return;
        };
        let key = NSString::from_str("contentLayoutRect");
        unsafe {
            let _: () = msg_send![
                &*window,
                removeObserver: self,
                forKeyPath: &*key,
                context: content_layout_context()
            ];
        }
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
    pub(super) fn teardown_window_runtime(&self) {
        // The TLS outlives every pane. Release its last committed text before this view's
        // address can be reused by another Objective-C object.
        self.clear_text_input_repeat();
        self.forget_restoration_cwd();
        crate::app::discard_restored_pending(self);
        let iv = self.ivars();
        iv.runtime_torn_down.set(true);
        self.stop_observing_content_layout();
        take_pending_session(self);
        iv.model_pump_started.set(false);
        // `performSelector:afterDelay:` retains its target. Cancel both activation
        // requests before invalidating the live source; their latches are a second
        // fail-closed guard if framework delivery was already dequeued.
        self.cancel_display_link_activation_checks();
        self.invalidate_display_link();
        unsafe {
            NSWorkspace::sharedWorkspace()
                .notificationCenter()
                .removeObserver(self.as_ref());
            NSNotificationCenter::defaultCenter().removeObserver(self.as_ref());
        };
        iv.renderer.borrow_mut().close_session();
    }

    pub(super) fn sync_window_state(&self) {
        let Some(window) = self.window() else { return };
        if !window.isKeyWindow() {
            // The key-up for a held key may be delivered to the application that became
            // active. Treat losing the key window as the end of this repeat series.
            self.clear_text_input_repeat();
        }
        let iv = self.ivars();
        let residency = self.sync_drawable_residency(&window);
        let drawable_ready = matches!(
            residency,
            DrawableResidencyAction::KeepResident | DrawableResidencyAction::Restore
        );
        let owns_caret = tab_pane_owns_caret(
            crate::window_background::is_selected_tab_view(self),
            self.is_key_pane(),
            self.panes_in_tab().len(),
        );
        let terminal_window_key = self.terminal_window_is_key();
        let now = current_time();
        let mut renderer = iv.renderer.borrow_mut();
        renderer.pacer.set_key(window.isKeyWindow());
        let window_visible = self.window_visible_for_presentation(&window);
        renderer.pacer.set_occluded(!window_visible);
        // One frame owed, not merely noted. A window uncovered while another app or the
        // settings panel holds focus is visible and not key, which is `Suspended` — it
        // would come back on screen showing whatever it was showing when it went away.
        renderer.pacer.wake_once(now);
        renderer.report_focus(terminal_window_key && owns_caret, now);
        drop(renderer);
        // A selected tab is resumed only after its full-size drawable and one owed frame
        // are ready. Hiding took the inverse order inside `sync_drawable_residency`, so no
        // callback can acquire a hidden tab's drawable between the two transitions.
        if matches!(residency, DrawableResidencyAction::Restore) {
            self.present_custom_tab_restore_frame();
        }
        if drawable_ready {
            self.resume_display_link();
        }
        if window_visible && iv.display_link_verify_on_visibility.replace(false) {
            self.arm_display_link_activation_verifier();
        }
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
        self.sync_window_title_resolved(crate::window_background::tab_pump_context(self));
    }

    fn sync_window_title_resolved(
        &self,
        tab_context: Option<crate::window_background::TabPumpContext>,
    ) {
        let iv = self.ivars();
        let Some(window) = self.window() else { return };
        let is_custom_tab = tab_context.is_some();
        let owns_title =
            tab_context.map_or_else(|| self.is_key_pane(), |context| context.owns_title);
        // The renderer borrow ends before AppKit is touched: updating custom header state
        // can lay out the window and come back through `resize_drawable`, which borrows the
        // renderer again.
        let wanted = {
            let renderer = iv.renderer.borrow();
            let last = iv.last_title.borrow();
            let folder = renderer
                .session_cwd()
                .and_then(|cwd| folder_label(cwd, home_dir()));
            let has_terminal_label = super::tab_title(renderer.title(), None, folder).is_some();
            if preserve_custom_initial_title(has_terminal_label, is_custom_tab) {
                // The controller already owns a synchronous initial path/blank label. Do
                // not even allocate the product fallback while PTY metadata is pending.
                None
            } else {
                match title_update(owns_title, renderer.title(), None, folder, last.as_deref()) {
                    TitleUpdate::Unchanged => return,
                    TitleUpdate::Forget => None,
                    TitleUpdate::Set(title) => Some(title.to_owned()),
                }
            }
        };
        let Some(wanted) = wanted else {
            iv.last_title.borrow_mut().take();
            return;
        };
        let set_directly = !crate::window_background::update_tab_title(self, &wanted)
            && crate::window_background::is_selected_tab_view(self);
        let next = NSString::from_str(&wanted);
        // Cached before the call, not after: should `setTitle:` ever come back through here,
        // a cache still holding the old title would agree to set it again.
        *iv.last_title.borrow_mut() = Some(wanted);
        if set_directly {
            window.setTitle(&next);
        }
    }

    pub(super) fn on_frame(&self, update: &CAMetalDisplayLinkUpdate) {
        let iv = self.ivars();
        iv.ticks.set(iv.ticks.get() + 1);

        if !iv.sized.get() || iv.drawable_suspended.get() {
            return;
        }
        if mt_core::latency::enabled() {
            mt_core::latency::mark_frame_tick(iv.renderer.borrow().latency_session_id());
        }
        self.arm_latency_probe_autorun();

        // Apple defines this as the animation timestamp for a CAMetalDisplayLink update.
        // It stays correct when ProMotion changes cadence dynamically.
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
            self.split_terminal(SplitAxis::Vertical, SplitSide::After);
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
        // measurement covers the selected smoothing policy too. The distance uses the same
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
            && !renderer.scroll_input(rate * frame_dt, now, true, false, false, now)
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

        let content_changed = renderer.poll_session(now);
        if content_changed {
            iv.input_poll_attempts.set(0);
        }
        let link_cursor_update = renderer.take_link_cursor_update();
        self.close_if_child_exited(&renderer);
        drop(renderer);
        if content_changed {
            self.sync_text_cursor_rects();
        }
        if let Some(over_link) = link_cursor_update {
            self.set_link_cursor(over_link);
        }
        let mut renderer = iv.renderer.borrow_mut();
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
        // An accepted key has no visible terminal result until PTY output arrives. Do
        // not let a cosmetic animation put another drawable ahead of that echo.
        if iv.input_poll_armed.get() && !content_changed {
            return;
        }
        // CAMetalDisplayLink already owns this update's drawable. Prepare and commit before
        // its presentation deadline; no frame path may call nextDrawable on the main thread.
        let frame_scheduled_at = current_time();
        let Some(cpu_start) = renderer.prepare_frame(now, frame_dt) else {
            return;
        };
        if mt_core::latency::enabled() {
            mt_core::latency::mark_frame_scheduled(
                renderer.latency_session_id(),
                update.targetTimestamp(),
                update.targetPresentationTimestamp(),
                frame_scheduled_at,
                nominal,
            );
        }

        let drawable = update.drawable();
        renderer.encode_frame(now, cpu_start, &drawable, mt_gpu::Present::OnCommandBuffer);
        let startup_content_ready = renderer.startup_content_ready();
        let startup_prompt_ready = renderer.shell_reached_prompt();
        iv.submitted.set(iv.submitted.get() + 1);
        crate::app::startup_mark_first_frame();
        if startup_content_ready {
            crate::app::startup_mark_first_content_frame();
        }
        if startup_prompt_ready {
            crate::app::startup_mark_first_prompt_frame();
        }
    }

    /// Prints what the bring-up run measured, then quits.
    ///
    /// `submitted` versus `ticks` is the pacer's report card: the display link keeps
    /// firing on an idle terminal, and the gap is every frame we did not burn.
    pub(super) fn report_and_stop(&self, now: f64) {
        mt_core::latency::report_incomplete();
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
        if latency_autorun_editing() {
            println!(
                "input-latency: editing pattern events={} deletions={} suggestions_seen={}",
                LATENCY_AUTORUN_POSTED.get(),
                LATENCY_AUTORUN_DELETIONS.get(),
                LATENCY_AUTORUN_SUGGESTIONS_SEEN.get(),
            );
        }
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
            if let Ok(needle) = std::env::var("MT_BUFFER_PROBE")
                && !needle.is_empty()
            {
                println!(
                    "startup-buffer-probe: {}",
                    r.buffer_occurrences_for_test(&needle)
                );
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

/// Whether the current pump must leave the controller's synchronous path/blank label in
/// place. Kept pure so the no-product-title-before-PTY invariant has a non-timing test.
pub(super) const fn preserve_custom_initial_title(
    has_terminal_label: bool,
    is_custom_tab: bool,
) -> bool {
    is_custom_tab && !has_terminal_label
}

#[cfg(test)]
mod repeat_tests {
    use super::*;

    const OWNER: usize = 0x51;

    fn key(key_code: u16) -> RepeatKey {
        RepeatKey::new(OWNER, key_code, NSEventModifierFlags::empty())
    }

    #[test]
    fn restoration_cwd_cache_tracks_only_real_per_pane_transitions() {
        let mut entries = Vec::new();
        assert!(!update_restoration_cwd(&mut entries, 1, None, false));
        assert!(!update_restoration_cwd(&mut entries, 1, None, false));
        assert!(update_restoration_cwd(
            &mut entries,
            1,
            Some("/tmp/one"),
            false
        ));
        assert!(!update_restoration_cwd(
            &mut entries,
            1,
            Some("/tmp/one"),
            false
        ));
        assert!(update_restoration_cwd(
            &mut entries,
            2,
            Some("/tmp/two"),
            false
        ));
        assert!(update_restoration_cwd(&mut entries, 1, None, true));
        assert_eq!(entries.iter().find(|entry| entry.0 == 1), Some(&(1, None)));
        assert_eq!(
            entries.iter().find(|entry| entry.0 == 2),
            Some(&(2, Some("/tmp/two".to_owned())))
        );

        forget_restoration_cwd(&mut entries, 1);
        assert_eq!(entries, vec![(2, Some("/tmp/two".to_owned()))]);
        forget_restoration_cwd(&mut entries, 99);
        assert_eq!(entries.len(), 1, "forgetting an unknown pane is idempotent");
    }

    #[test]
    fn unchanged_restoration_cwd_check_is_allocation_free() {
        let mut entries = vec![(OWNER, Some("/tmp/stable".to_owned()))];
        let (allocations, requested_bytes) = crate::keys::tests::s070f_measure_allocations(|| {
            for _ in 0..10_000 {
                assert!(!update_restoration_cwd(
                    &mut entries,
                    OWNER,
                    Some("/tmp/stable"),
                    false,
                ));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(requested_bytes, 0);
    }

    #[test]
    fn restored_local_cwd_survives_unknown_startup_but_remote_osc_clears_it() {
        let mut entries = vec![(OWNER, Some("/restored/project".to_owned()))];
        assert!(!update_restoration_cwd(&mut entries, OWNER, None, false));
        assert_eq!(entries, vec![(OWNER, Some("/restored/project".to_owned()))]);

        assert!(update_restoration_cwd(&mut entries, OWNER, None, true));
        assert_eq!(entries, vec![(OWNER, None)]);
        assert!(update_restoration_cwd(
            &mut entries,
            OWNER,
            Some("/new/local/project"),
            false
        ));
        assert_eq!(
            entries,
            vec![(OWNER, Some("/new/local/project".to_owned()))]
        );
    }

    #[test]
    fn remote_cwd_wins_before_the_periodic_cache_cleanup() {
        let cache_was_read = std::cell::Cell::new(false);
        let cwd = resolve_session_cwd(None, true, || {
            cache_was_read.set(true);
            Some("/stale/local/project".to_owned())
        });
        assert_eq!(cwd, None);
        assert!(!cache_was_read.get());
    }

    #[test]
    fn latency_editing_workload_types_suggestible_commands_then_deletes_them() {
        let cycle_len = EDITING_COMMANDS
            .iter()
            .map(|command| command.len() * 2)
            .sum::<usize>();
        let mut rendered = String::new();
        let mut suggestions = Vec::new();
        let mut deletions = 0usize;

        for index in 0..cycle_len {
            let event = latency_autorun_event(index, true);
            if event.deletion {
                rendered.pop().expect("Backspace has a character to delete");
                deletions += 1;
            } else {
                rendered.push_str(event.characters);
            }
            if mt_core::inline_suffix(&rendered, rendered.chars().count()).is_some() {
                suggestions.push(rendered.clone());
            }
        }

        assert!(rendered.is_empty());
        assert_eq!(
            deletions,
            EDITING_COMMANDS.iter().map(|c| c.len()).sum::<usize>()
        );
        assert_eq!(suggestions, ["git st", "cargo cl", "docker co"]);
        assert_eq!(
            latency_autorun_event(cycle_len, true),
            latency_autorun_event(0, true),
            "the editing workload must cycle without growing state"
        );
        assert_eq!(
            latency_autorun_event(123, false),
            LatencyAutorunEvent {
                characters: "x",
                key_code: 7,
                deletion: false,
            },
            "the established single-key latency gate changed"
        );
    }

    fn committed(state: &mut TextInputState, key: RepeatKey, text: &str) {
        state.begin(key, false, false);
        state.note_callback(OWNER);
        state.note_commit(OWNER, text.to_owned());
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::Consumed
        );
        assert_eq!(state.repeat_text(), Some(text));
    }

    #[test]
    fn repeat_state_stays_compact_and_moves_the_commit_without_copying() {
        assert_eq!(std::mem::size_of::<RepeatKey>(), 16);
        assert_eq!(std::mem::size_of::<RepeatText>(), 40);
        assert_eq!(std::mem::size_of::<ActiveTextInput>(), 48);
        assert_eq!(std::mem::size_of::<TextInputState>(), 88);

        let mut state = TextInputState::default();
        let key = key(7);
        let text = String::from("x");
        let allocation = text.as_ptr();
        state.begin(key, false, false);
        state.note_callback(OWNER);
        state.note_commit(OWNER, text);
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::Consumed
        );
        let cached = state.repeat.as_ref().expect("committed text is cached");
        assert_eq!(cached.text.as_ptr(), allocation);
    }

    #[test]
    fn repeat_key_packs_every_device_independent_modifier_bit_without_aliasing() {
        for modifiers in 0u32..=u16::MAX.into() {
            let flags = NSEventModifierFlags::from_bits_retain((modifiers as usize) << 16);
            let packed = RepeatKey::new(OWNER, 0xa55a, flags);
            assert_eq!(packed.key_code(), 0xa55a);
            assert_eq!(packed.event >> 16, modifiers);
        }

        let device_dependent = NSEventModifierFlags::from_bits_retain(0xffff);
        assert_eq!(
            RepeatKey::new(OWNER, 7, device_dependent),
            RepeatKey::new(OWNER, 7, NSEventModifierFlags::empty())
        );
    }

    #[test]
    fn clearing_an_owner_releases_only_that_panes_repeat_state() {
        let mut state = TextInputState::default();
        let first = key(7);
        committed(&mut state, first, "x");

        state.clear_owner(OWNER + 1);
        assert_eq!(state.repeat_text(), Some("x"));
        state.clear_owner(OWNER);
        assert_eq!(state.repeat_text(), None);
    }

    #[test]
    fn a_cross_pane_callback_invalidates_the_single_global_transaction() {
        let mut state = TextInputState::default();
        let first = key(7);
        committed(&mut state, first, "x");
        state.begin(first, true, false);

        state.note_callback(OWNER + 1);
        assert!(state.active.is_none());
        assert_eq!(state.repeat_text(), None);
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::Consumed
        );
    }

    #[test]
    fn cached_repeat_transitions_are_allocation_free() {
        let mut state = TextInputState::default();
        let key = key(7);
        committed(&mut state, key, "x");
        let mut fallbacks = 0usize;
        let (allocations, requested_bytes) = crate::keys::tests::s070f_measure_allocations(|| {
            for _ in 0..10_000 {
                state.begin(key, true, false);
                fallbacks += usize::from(
                    state.finish(OWNER, true, false) == TextInputDecision::RepeatFallback,
                );
                std::hint::black_box(state.repeat_text());
            }
        });
        assert_eq!(fallbacks, 10_000);
        assert_eq!(allocations, 0);
        assert_eq!(requested_bytes, 0);
    }

    #[test]
    #[ignore = "manual release-profile hot-path sample"]
    fn cached_repeat_transition_measurement() {
        let mut state = TextInputState::default();
        let key = key(7);
        committed(&mut state, key, "x");
        let iterations = 5_000_000usize;
        let mut elapsed = std::time::Duration::ZERO;
        let (allocations, requested_bytes) = crate::keys::tests::s070f_measure_allocations(|| {
            let start = std::time::Instant::now();
            for _ in 0..iterations {
                state.begin(key, true, false);
                std::hint::black_box(state.finish(OWNER, true, false));
            }
            elapsed = start.elapsed();
        });
        println!(
            "repeat_state iterations={iterations} ns_per_repeat={:.3} allocations={allocations} requested_bytes={requested_bytes} state_bytes={}",
            elapsed.as_nanos() as f64 / iterations as f64,
            std::mem::size_of::<TextInputState>(),
        );
        assert_eq!(allocations, 0);
        assert_eq!(requested_bytes, 0);
    }

    #[test]
    fn reported_letter_repeats_fall_back_only_after_a_real_commit() {
        // US virtual key codes for x, v, b, m, f, j, q and p — the reported set.
        for (key_code, text) in [
            (7, "x"),
            (9, "v"),
            (11, "b"),
            (46, "m"),
            (3, "f"),
            (38, "j"),
            (12, "q"),
            (35, "p"),
        ] {
            let mut state = TextInputState::default();
            let key = key(key_code);
            committed(&mut state, key, text);
            for _ in 0..30 {
                state.begin(key, true, false);
                assert_eq!(
                    state.finish(OWNER, true, false),
                    TextInputDecision::RepeatFallback,
                    "{text} repeat was swallowed"
                );
                assert_eq!(state.repeat_text(), Some(text));
            }
        }
    }

    #[test]
    fn repeat_fallback_is_key_code_agnostic_across_the_full_nsevent_domain() {
        for key_code in 0..=u16::MAX {
            let mut state = TextInputState::default();
            let key = key(key_code);
            committed(&mut state, key, "λ");
            state.begin(key, true, false);
            assert_eq!(
                state.finish(OWNER, true, false),
                TextInputDecision::RepeatFallback,
                "key code {key_code:#06x} did not preserve its committed text"
            );
            assert_eq!(state.repeat_text(), Some("λ"));
        }
    }

    #[test]
    fn no_key_code_can_repeat_without_a_real_commit() {
        for key_code in 0..=u16::MAX {
            let mut state = TextInputState::default();
            state.begin(key(key_code), true, false);
            assert_eq!(
                state.finish(OWNER, true, false),
                TextInputDecision::Consumed,
                "key code {key_code:#06x} invented repeat text"
            );
            assert_eq!(state.repeat_text(), None);
        }
    }

    #[test]
    fn text_and_editing_routes_partition_the_full_key_code_domain() {
        for key_code in 0..=u16::MAX {
            let editing = keys::is_editing_key(key_code);
            assert_eq!(
                text_input_owns_key(
                    false,
                    NSEventModifierFlags::empty(),
                    key_code,
                    EffectiveOptionMode::Native,
                ),
                !editing,
                "plain key code {key_code:#06x} crossed the text/editing boundary"
            );
            for chord in [
                NSEventModifierFlags::Control,
                NSEventModifierFlags::Command,
                NSEventModifierFlags::Control | NSEventModifierFlags::Command,
            ] {
                assert!(
                    !text_input_owns_key(false, chord, key_code, EffectiveOptionMode::Native,),
                    "terminal chord {key_code:#06x}/{chord:?} entered text input"
                );
            }
            assert!(text_input_owns_key(
                true,
                NSEventModifierFlags::Control | NSEventModifierFlags::Command,
                key_code,
                EffectiveOptionMode::Esc,
            ));
        }
    }

    #[test]
    fn every_editing_key_has_a_stable_direct_repeat_encoding() {
        for key_code in 0..=u16::MAX {
            if !keys::is_editing_key(key_code) {
                continue;
            }
            // Application-keypad mode gives every keypad key an unambiguous terminal
            // sequence; the other editing keys have direct sequences in every mode.
            let first =
                keys::encode_with_modes(key_code, "", Modifiers::default(), false, true, false);
            let repeated =
                keys::encode_with_modes(key_code, "", Modifiers::default(), false, true, false);
            assert!(
                first.is_some(),
                "editing key {key_code:#06x} was not encoded"
            );
            assert_eq!(
                first, repeated,
                "editing key {key_code:#06x} changed on repeat"
            );
        }
    }

    #[test]
    fn an_input_method_commit_on_repeat_is_never_duplicated() {
        let mut state = TextInputState::default();
        let key = key(7);
        committed(&mut state, key, "x");
        state.begin(key, true, false);
        state.note_commit(OWNER, "x".to_owned());
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::Consumed
        );
        assert_eq!(state.repeat_text(), Some("x"));
    }

    #[test]
    fn an_input_method_callback_that_aborts_before_commit_fails_closed() {
        let mut state = TextInputState::default();
        let key = key(7);
        committed(&mut state, key, "x");
        state.begin(key, true, false);
        state.note_callback(OWNER);
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::Consumed
        );
        assert_eq!(state.repeat_text(), None);
    }

    #[test]
    fn composition_and_dead_keys_fail_closed() {
        let mut state = TextInputState::default();
        let key = key(14);
        state.begin(key, false, false);
        state.note_composition();
        assert_eq!(state.finish(OWNER, true, true), TextInputDecision::Consumed);
        assert_eq!(state.repeat_text(), None);

        state.begin(key, true, true);
        assert_eq!(state.finish(OWNER, true, true), TextInputDecision::Consumed);
        assert_eq!(state.repeat_text(), None);
    }

    #[test]
    fn unhandled_text_still_reaches_the_existing_encoder() {
        let mut state = TextInputState::default();
        state.begin(key(7), false, false);
        assert_eq!(
            state.finish(OWNER, false, false),
            TextInputDecision::FallThrough
        );
    }

    #[test]
    fn utf8_is_repeated_exactly_and_key_up_or_modifier_changes_clear_it() {
        let mut state = TextInputState::default();
        let plain = key(7);
        committed(&mut state, plain, "ж");
        state.begin(plain, true, false);
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::RepeatFallback
        );
        assert_eq!(state.repeat_text(), Some("ж"));

        state.clear_key(OWNER, plain.key_code());
        assert_eq!(state.repeat_text(), None);

        committed(&mut state, plain, "x");
        let shifted = RepeatKey::new(OWNER, plain.key_code(), NSEventModifierFlags::Shift);
        state.begin(shifted, true, false);
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::Consumed
        );
        assert_eq!(state.repeat_text(), None);
    }

    #[test]
    fn every_relevant_modifier_change_invalidates_repeat_text() {
        for modifiers in [
            NSEventModifierFlags::CapsLock,
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Control,
            NSEventModifierFlags::Option,
            NSEventModifierFlags::Command,
            NSEventModifierFlags::NumericPad,
            NSEventModifierFlags::Help,
            NSEventModifierFlags::Function,
        ] {
            let mut state = TextInputState::default();
            let plain = key(7);
            committed(&mut state, plain, "x");
            state.begin(
                RepeatKey::new(OWNER, plain.key_code(), modifiers),
                true,
                false,
            );
            assert_eq!(
                state.finish(OWNER, true, false),
                TextInputDecision::Consumed,
                "modifier class {modifiers:?} reused stale repeat text"
            );
            assert_eq!(state.repeat_text(), None);
        }
    }

    #[test]
    fn an_empty_callback_invalidates_the_previous_repeat_text() {
        let mut state = TextInputState::default();
        let key = key(7);
        committed(&mut state, key, "x");
        state.begin(key, true, false);
        state.note_commit(OWNER, String::new());
        assert_eq!(
            state.finish(OWNER, true, false),
            TextInputDecision::Consumed
        );
        assert_eq!(state.repeat_text(), None);
    }
}
