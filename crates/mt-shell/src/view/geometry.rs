use super::*;

/// Three buffers are intentional: the display link owns one while Core Animation may
/// still be scanning out another. With two, callback work became more expensive without
/// moving the display link's presentation target closer to input.
pub(crate) const MAX_DRAWABLE_COUNT: usize = 3;
pub(crate) const DISPLAY_SYNC_ENABLED: bool = true;

pub(crate) fn configure_layer(layer: &CAMetalLayer, device: &ProtocolObject<dyn MTLDevice>) {
    layer.setDevice(Some(device));
    layer.setPixelFormat(DRAWABLE_FORMAT);
    layer.setFramebufferOnly(true);
    layer.setMaximumDrawableCount(MAX_DRAWABLE_COUNT);
    layer.setDisplaySyncEnabled(DISPLAY_SYNC_ENABLED);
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
    // from the ink. The vertical corner is still a choice nothing here has measured: a
    // horizontal divider drag never shows a stale texture at all, because `NSSplitView`
    // raises `inLiveResize` on its panes for the drag (measured 2026-08-23 with a
    // stand-alone probe, nested containers included), so every `setFrameSize:` of the
    // drag draws its frame synchronously into the same transaction as the bounds change
    // (`resize_drawable`, `presentsWithTransaction`).
    layer.setContentsGravity(unsafe { kCAGravityTopLeft });

    // CAMetalDisplayLink owns drawable acquisition and hands each update its drawable;
    // no independent `nextDrawable()` call may compete with it on the main thread.
}

pub(super) fn is_window_visible(window: &NSWindow) -> bool {
    use objc2_app_kit::NSWindowOcclusionState;
    window
        .occlusionState()
        .contains(NSWindowOcclusionState::Visible)
}

/// The system's Reduce Motion setting.
///
/// The renderer uses this to suppress decorative motion while retaining static state.
pub(super) fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// An `NSEvent` as the overlay understands it (`mt-gpu` imports no AppKit).
///
/// Editing keys come from the key code, because that is the only thing that is the same
/// on every layout; a character comes from `characters`, not
/// `charactersIgnoringModifiers`, so a shifted letter arrives shifted.
#[cfg(test)]
pub(crate) fn overlay_key_of(event: &NSEvent) -> Option<mt_gpu::Key> {
    overlay_key_of_layout(event, true)
}

pub(crate) fn overlay_key_of_layout(
    event: &NSEvent,
    layout_uses_ascii_letters: bool,
) -> Option<mt_gpu::Key> {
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
                let chars = event.charactersIgnoringModifiers()?.to_string();
                let c = keys::shortcut_ascii_for_layout(
                    event.keyCode(),
                    &chars,
                    layout_uses_ascii_letters,
                )?;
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
pub(super) fn button_of(event: &NSEvent) -> Button {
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
pub(super) fn link_hover_armed(flags: NSEventModifierFlags) -> bool {
    flags.contains(NSEventModifierFlags::Command)
}

/// The full affordance predicate: the chord is inert unless this terminal window owns
/// keyboard focus. `mouseMoved:` can still be delivered to an inactive window because
/// the Settings gear keeps that event stream enabled, so modifier state alone is not a
/// sufficient guard.
pub(super) fn link_interaction_armed(flags: NSEventModifierFlags, window_key: bool) -> bool {
    window_key && link_hover_armed(flags)
}

/// Revalidates a hover claim where it mutates renderer and process-wide ownership state.
/// Event producers may be stale by the time they arrive, so both coordinate paths share
/// this final focus/overlay gate instead of trusting their callers. `visible` is lazy so
/// the ancestor walk runs only while ⌘ is held: a hidden custom tab keeps its frame and
/// its 20 Hz pump, and would otherwise claim the hover from the selected tab every tick.
pub(super) fn link_hover_operation_armed(
    event_armed: bool,
    window_key: bool,
    overlay_focused: bool,
    visible: impl FnOnce() -> bool,
) -> bool {
    event_armed && window_key && !overlay_focused && visible()
}

/// Half-open on the far edges, the way `NSMouseInRect` is: two panes share a boundary, and
/// a point on it has to belong to exactly one of them.
pub(super) fn rect_contains(rect: NSRect, point: NSPoint) -> bool {
    point.x >= rect.origin.x
        && point.y >= rect.origin.y
        && point.x < rect.origin.x + rect.size.width
        && point.y < rect.origin.y + rect.size.height
}

/// Which terminal-owned text surfaces advertise native text selection to AppKit.
/// Kept as two bits so the display-link pump can compare it without allocating or
/// invalidating cursor rects unless ownership actually changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TextCursorPolicy {
    pub(super) grid: bool,
    pub(super) dock: bool,
}

pub(super) const fn text_cursor_policy(
    overlay_open: bool,
    input_dock: bool,
    child_mouse_tracking: bool,
) -> TextCursorPolicy {
    TextCursorPolicy {
        // A child which requested mouse reports owns ordinary grid gestures. Advertising
        // text selection there would promise an action the next press does not perform.
        grid: !overlay_open && !child_mouse_tracking,
        // The dock is terminal chrome and is routed before child mouse reporting.
        dock: !overlay_open && input_dock,
    }
}

/// Converts the renderer's top-left-origin device-pixel geometry to AppKit's
/// bottom-left-origin point geometry.
pub(super) fn device_rect_in_view(
    bounds_height: f64,
    scale: f64,
    [x, y, width, height]: [f64; 4],
) -> NSRect {
    let scale = scale.max(f64::EPSILON);
    NSRect::new(
        NSPoint::new(x / scale, bounds_height - (y + height) / scale),
        NSSize::new(width / scale, height / scale),
    )
}

/// Device-space hit testing for renderer rectangles. Keeping the same half-open far
/// edges as [`rect_contains`] prevents two adjacent text surfaces from both claiming a
/// boundary pixel.
pub(super) fn device_rect_contains([left, top, width, height]: [f64; 4], [x, y]: [f64; 2]) -> bool {
    x >= left && y >= top && x < left + width && y < top + height
}

pub(super) fn text_cursor_contains(
    policy: TextCursorPolicy,
    layout: &mt_gpu::GridLayout,
    [x, y]: [f64; 2],
) -> bool {
    let grid = policy.grid
        && device_rect_contains(
            [
                layout.pad_x,
                layout.pad_y,
                f64::from(layout.cols) * layout.cell_w,
                f64::from(layout.rows) * layout.cell_h,
            ],
            [x, y],
        );
    let (dock_top, dock_height) = layout.card_band();
    grid || (policy.dock
        && device_rect_contains([0.0, dock_top, layout.viewport[0], dock_height], [x, y]))
}

/// Whether the window should be posting `mouseMoved:`.
///
/// This is a per-motion cost on the main thread, so the answer has to be `false` the
/// instant nothing is listening — see `sync_mouse_moved_events` for what asks.
pub(super) fn wants_mouse_moved(
    panel_open: bool,
    hover_armed: bool,
    terminal_motion: bool,
    settings_button_hover: bool,
) -> bool {
    panel_open || hover_armed || terminal_motion || settings_button_hover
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
pub(super) fn dragged_types() -> Retained<NSArray<NSPasteboardType>> {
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

pub(super) fn input_loss_is_audible(accepted: bool, child_exited: bool) -> bool {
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
pub(super) fn pane_owns_caret(is_key_pane: bool, pane_count: usize) -> bool {
    pane_count <= 1 || is_key_pane
}

/// Applies the custom-tab visibility boundary to the existing per-pane caret rule.
///
/// A hidden single-pane tab shares its selected tab's key `NSWindow`; without this outer
/// predicate the legacy "one pane always owns its caret" rule also reports DECSET 1004
/// focus for every hidden tab.
pub(super) fn tab_pane_owns_caret(
    is_selected_tab: bool,
    is_key_pane: bool,
    pane_count: usize,
) -> bool {
    is_selected_tab && pane_owns_caret(is_key_pane, pane_count)
}

pub(super) fn modifiers_of(event: &NSEvent) -> MouseModifiers {
    let flags = event.modifierFlags();
    MouseModifiers {
        shift: flags.contains(NSEventModifierFlags::Shift),
        alt: flags.contains(NSEventModifierFlags::Option),
        control: flags.contains(NSEventModifierFlags::Control),
    }
}

/// The text of an `NSString` or `NSAttributedString`, which is what an input method
/// may hand to `insertText:` or `setMarkedText:` — the protocol allows either.
pub(super) fn text_of(object: &AnyObject) -> String {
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
pub(super) fn open_target(target: &str) {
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
pub(super) fn is_us_input_source_id(identifier: &str) -> bool {
    matches!(
        identifier,
        "com.apple.keylayout.US" | "com.apple.keylayout.ABC"
    )
}

pub(super) fn effective_option_mode(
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
pub(super) fn legacy_us_dead_key(flags: NSEventModifierFlags, key_code: u16) -> bool {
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
pub(super) fn text_input_owns_key(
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
pub(super) fn option_side_policy(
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
pub(super) fn terminal_modifiers(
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
pub(super) fn selection_origin_at(
    point: [f64; 2],
    cell: Option<(u16, u16)>,
) -> Option<SelectionOrigin> {
    cell.map(|cell| SelectionOrigin {
        point,
        target: SelectionTarget::Grid(cell),
    })
}

/// Where a release is reported: under the pointer, or — once the pointer has left the
/// grid — wherever the child last saw the button.
pub(super) fn release_report_cell(
    current: Option<(u16, u16)>,
    owed: Option<(u16, u16)>,
) -> Option<(u16, u16)> {
    current.or(owed)
}

/// Whether mouse-up belongs to the child rather than a local selection gesture.
///
/// A reported press always gets its matching release. Otherwise current tracking is
/// enough only while the terminal has not already taken the gesture for selection;
/// tracking enabled mid-drag must not manufacture a release for a press the child never
/// received.
pub(super) const fn child_owns_mouse_release(
    tracking_active: bool,
    local_selection_active: bool,
    reported_press: bool,
) -> bool {
    reported_press || (tracking_active && !local_selection_active)
}

/// Slot for a button in `ReleaseOwed`. A match rather than `as usize`, so a new variant
/// is a compile error here instead of an out-of-range index at runtime.
pub(super) const fn button_index(button: Button) -> usize {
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
pub(super) struct ReleaseOwed([Option<(u16, u16)>; 5]);

impl ReleaseOwed {
    pub(super) fn is_owed(&self, button: Button) -> bool {
        self.0[button_index(button)].is_some()
    }

    pub(super) fn mark_pressed(&mut self, button: Button, cell: (u16, u16)) {
        self.0[button_index(button)] = Some(cell);
    }

    /// Keeps the fallback coordinate current while the button is down. Deliberately does
    /// not create a debt: tracking switched on mid-gesture would otherwise owe a release
    /// for a press the child never saw.
    pub(super) fn note_drag(&mut self, button: Button, cell: (u16, u16)) {
        let slot = &mut self.0[button_index(button)];
        if slot.is_some() {
            *slot = Some(cell);
        }
    }

    /// Clears the debt as it hands it over, so one press can force at most one release.
    pub(super) fn take_owed(&mut self, button: Button) -> Option<(u16, u16)> {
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
pub(super) fn autoscroll_lines_per_second(overshoot: f64) -> f64 {
    if overshoot == 0.0 {
        return 0.0;
    }
    let ramp = (overshoot.abs() / AUTOSCROLL_FULL_TILT_POINTS).min(1.0);
    let rate = AUTOSCROLL_MIN_LINES + (AUTOSCROLL_MAX_LINES - AUTOSCROLL_MIN_LINES) * ramp * ramp;
    if overshoot < 0.0 { rate } else { -rate }
}

pub(super) fn selection_drag_started(origin: [f64; 2], current: [f64; 2]) -> bool {
    let dx = current[0] - origin[0];
    let dy = current[1] - origin[1];
    dx * dx + dy * dy >= SELECTION_DRAG_THRESHOLD_POINTS * SELECTION_DRAG_THRESHOLD_POINTS
}

/// Only an unmodified first click may move the live shell cursor. Caps Lock is not an
/// editing modifier and is deliberately ignored.
pub(super) fn prompt_click_armed(click_count: isize, modifiers: NSEventModifierFlags) -> bool {
    click_count == 1
        && !modifiers.intersects(
            NSEventModifierFlags::Shift
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option
                | NSEventModifierFlags::Command,
        )
}

pub(super) fn titlebar_contains_y(view_height: f64, y: f64) -> bool {
    y >= (view_height - TITLEBAR_POINTS).max(0.0) && y <= view_height
}

/// How much of a full-size content view is covered at the top by AppKit chrome.
/// Both rectangles are in window coordinates; `contentLayoutRect` is the public
/// unobscured-content boundary and grows downward when system titlebar chrome appears.
pub(super) fn content_layout_top_inset(content: NSRect, layout: NSRect) -> f64 {
    let content_top = content.origin.y + content.size.height;
    let layout_top = layout.origin.y + layout.size.height;
    let inset = content_top - layout_top;
    if inset.is_finite() {
        inset.clamp(0.0, content.size.height.max(0.0))
    } else {
        0.0
    }
}

/// Where the split view `split_terminal` builds has to go.
///
/// Split out of the AppKit call because that call cannot be tested: an `NSView` needs a
/// `MainThreadMarker` and the test harness runs on worker threads. The decision is the
/// whole of the bug — the old code took the first arm unconditionally, so a second
/// `⌘⇧D` replaced the window's contents with a split containing only the focused pane
/// and dropped whatever else was in the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SplitPlacement {
    /// The pane is the window's whole content: the split becomes the new content view.
    ContentView,
    /// The pane is the `index`-th subview of a split: the new split takes that slot and
    /// the panes on either side of it stay where they are.
    InParentSplit { index: usize },
    /// The pane hangs off something this code does not model.
    Unknown,
}

/// The axis a split divides. This follows AppKit's naming: a vertical split has a vertical
/// divider and panes beside one another; a horizontal split stacks panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitAxis {
    Vertical,
    Horizontal,
}

impl SplitAxis {
    pub(super) fn is_vertical(self) -> bool {
        self == Self::Vertical
    }
}

/// iTerm2's split pair: `⌘D` beside the pane, `⌘⇧D` below it.
pub(super) fn split_chord(key_code: u16, chars: &str, mods: Modifiers) -> Option<SplitAxis> {
    if !mods.command
        || mods.control
        || mods.option
        || keys::shortcut_ascii(key_code, chars) != Some('d')
    {
        return None;
    }
    Some(if mods.shift {
        SplitAxis::Horizontal
    } else {
        SplitAxis::Vertical
    })
}

/// Which side of the pane being split the new terminal takes along [`SplitAxis`].
///
/// Keeping order separate from axis is what lets the ownership-sensitive tree surgery in
/// `split_terminal` stay one path: Right and Down are both `After`, while Left and Up are
/// both `Before`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitSide {
    After,
    Before,
}

/// Which of the new split's two slots the new pane takes.
///
/// The whole of the left/right difference, and split out for the reason
/// [`split_placement`] is: the two `addSubview` calls it decides between cannot be run
/// without a window, and getting them the wrong way round is invisible in a screenshot of
/// two identical panes.
pub(super) fn new_pane_slot(side: SplitSide) -> usize {
    match side {
        SplitSide::After => 1,
        SplitSide::Before => 0,
    }
}

/// The pane being split and the newcomer, in the order they will sit in. `addSubview:`
/// appends, so this *is* left to right — and it is driven by `new_pane_slot` rather than by
/// a second match, so the tested decision is the one the window gets.
pub(super) fn in_order<'a>(
    side: SplitSide,
    pane: &'a NSView,
    second: &'a NSView,
) -> [&'a NSView; 2] {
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
pub(super) fn split_placement(
    is_content_view: bool,
    index_in_split_parent: Option<usize>,
) -> SplitPlacement {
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
pub(super) enum PaneRemoval {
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
pub(super) fn pane_removal(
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
pub(super) enum ExitDisposition {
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
pub(super) const STARTUP_GRACE_SECONDS: f64 = 3.0;

/// The owner's call, after using Ghostty and Warp: the terminal closes when its child does
/// and focus lands on a neighbour, instead of a window sitting there with a footer in it.
///
/// **Any** end counts — `exit`, a non-zero exit, and death by a signal alike. A signalled
/// child keeping its window was offered as a deviation and turned down ("yes, do it like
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
pub(super) fn exit_disposition(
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
pub(super) enum BellAction {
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
pub(super) fn bell_action(
    mode: mt_core::settings::BellMode,
    window_is_key: bool,
) -> Option<BellAction> {
    use mt_core::settings::BellMode;
    match mode {
        BellMode::Off | BellMode::Visual => None,
        BellMode::Audible => Some(BellAction::Beep),
        BellMode::Attention => (!window_is_key).then_some(BellAction::Attention),
    }
}

/// Whether `window.opacity` leaves the window opaque.
///
/// A free function with the comparison written out once: `isOpaque` is asked by AppKit
/// and the layer is configured from the same answer. Those callers must never disagree,
/// which a `>=` repeated in several places eventually would.
/// Anything at or above 1.0 is opaque, which is the shipped value and the path this build
/// took before the row existed (`R9e-06`).
pub(super) fn window_is_opaque(opacity: f64) -> bool {
    opacity >= 1.0
}

/// Which pane takes the keyboard when the one at `closing` goes, as an index into the
/// window's pane list *before* the removal.
///
/// The pane to the right, so a run of `⌘W` walks along the window instead of jumping back
/// to the start; the one to the left when the closing pane is the last, because there is
/// no right. Something has to be chosen: a window whose first responder has just been
/// removed makes the window itself first responder, and a window swallows keystrokes.
pub(super) fn pane_to_focus_after_close(count: usize, closing: usize) -> Option<usize> {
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
pub(super) fn neighbour_pane(count: usize, index: usize, delta: isize) -> Option<usize> {
    if count < 2 || index >= count {
        return None;
    }
    let wrapped = (index as isize + delta).rem_euclid(count as isize);
    Some(wrapped as usize)
}

/// The direction a `⌘⌥` arrow moves the keyboard, on screen rather than in a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusDirection {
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
#[cfg(test)]
pub(super) fn claims_pane_chord(
    key_code: u16,
    mods: Modifiers,
    chars: &str,
    plain_command: bool,
    overlay_has_focus: bool,
) -> bool {
    claims_pane_chord_for_layout(
        key_code,
        mods,
        chars,
        plain_command,
        overlay_has_focus,
        true,
    )
}

pub(super) fn claims_pane_chord_for_layout(
    key_code: u16,
    mods: Modifiers,
    chars: &str,
    plain_command: bool,
    overlay_has_focus: bool,
    layout_uses_ascii_letters: bool,
) -> bool {
    if keys::is_command_editing_shortcut(key_code, mods) {
        return true;
    }
    if !plain_command {
        return false;
    }
    if is_maximize_chord(key_code, mods) {
        return true;
    }
    if matches!(key_code, keys::vk::UP | keys::vk::DOWN) {
        return true;
    }
    let shortcut = keys::shortcut_ascii_for_layout(key_code, chars, layout_uses_ascii_letters);
    // These are unshifted only. Their shifted neighbours have no action; claiming one
    // would swallow the chord before AppKit can continue routing it. `⌘G` is the exception
    // because `⌘⇧G` is the paired previous-match action.
    let unshifted = !mods.shift && matches!(shortcut, Some('a' | 'e' | 'f' | 'j' | 'k'));
    unshifted
        || clipboard_chord(shortcut, mods).is_some()
        || shortcut == Some('g')
        // No `⌘T`: this claim is what returns `handled` to AppKit, so keeping it after
        // `on_key`'s arm went would swallow the chord and leave the menu's New Tab
        // unreachable. `⌘K` is claimed for the opposite reason — without it AppKit hands
        // it to the menu bar and `keyDown:` never sees it. `⌘,` used to be claimed here
        // too, back when Settings had an arm in `on_key`; it does not any more (the menu
        // item owns the chord), and the claim outlived it — silently eating the keystroke
        // on every layout where the physical comma key's unshifted character is actually
        // `","`, which was most of them.
        // The three font-size chords. Claimed as of `R9f-01`, and the claim is what keeps
        // the View menu's new items *badges*: AppKit offers a key equivalent to the view
        // tree before the menu, so the focused pane still runs `font_size_chord` and the
        // item only ever fires from a click. Without this the menu would quietly become
        // the live path for a chord that has worked from `keyDown:` all along.
        || !mods.shift && matches!(shortcut, Some('=' | '-' | '0'))
        // `⌘+` on a physical-key layout only; on Latin it arrives as `'+'`, unclaimed, for the View menu's `+` item.
        || mods.shift && shortcut == Some('=')
        // `⌘⇧R` resets the visible settings section, and only means anything while that
        // screen is up.
        || mods.shift && shortcut == Some('r') && overlay_has_focus
        || mods.shift && matches!(shortcut, Some('p' | 'd'))
        || tab_bracket_step(key_code, chars, mods, layout_uses_ascii_letters).is_some()
        || !mods.shift && matches!(shortcut, Some('[' | ']'))
        || !mods.shift && shortcut == Some('d')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClipboardChord {
    Copy,
    Paste,
}

/// The exact clipboard bindings shared by ownership and execution.
/// Shifted neighbours are intentionally unbound; classifying and executing them through
/// one predicate prevents a pane from declining `Cmd+Shift+C/V` and later acting on it.
pub(super) fn clipboard_chord(shortcut: Option<char>, mods: Modifiers) -> Option<ClipboardChord> {
    if !mods.command || mods.control || mods.option || mods.shift {
        return None;
    }
    match shortcut {
        Some('c') => Some(ClipboardChord::Copy),
        Some('v') => Some(ClipboardChord::Paste),
        _ => None,
    }
}

/// Whether `performKeyEquivalent:` consumes an event before AppKit offers it to a menu.
/// Pane-local actions require the focused pane; tab actions are window-wide and may be
/// claimed by any pane because every pane gives the same answer.
#[cfg(test)]
pub(super) fn handles_key_equivalent(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    is_key_pane: bool,
    overlay_has_focus: bool,
) -> bool {
    handles_key_equivalent_for_layout(key_code, chars, mods, is_key_pane, overlay_has_focus, true)
}

pub(super) fn handles_key_equivalent_for_layout(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    is_key_pane: bool,
    overlay_has_focus: bool,
    layout_uses_ascii_letters: bool,
) -> bool {
    let plain_command = mods.command && !mods.control && !mods.option;
    claims_pane_chord_for_layout(
        key_code,
        mods,
        chars,
        plain_command,
        overlay_has_focus,
        layout_uses_ascii_letters,
    ) && is_key_pane
        || focus_direction(key_code, mods).is_some() && is_key_pane
        || tab_step(key_code, mods).is_some()
        || goto_tab(key_code, chars, mods).is_some()
}

pub(super) fn focus_direction(key_code: u16, mods: Modifiers) -> Option<FocusDirection> {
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

/// The one physical gesture that accepts terminal-owned ghost text. Everything modified
/// remains a ZLE/AppKit editing chord and must continue through the ordinary encoder.
pub(super) fn native_suggestion_accept_chord(key_code: u16, mods: Modifiers) -> bool {
    key_code == keys::vk::RIGHT && mods == Modifiers::default()
}

/// Plain Shift plus an arrow moves the active edge of an existing grid selection.
///
/// Modified variants keep their established terminal meanings. In particular,
/// Option+Shift and Command+Shift still reach the shell/dock instead of silently gaining
/// a second, incomplete word/line-selection vocabulary here.
pub(super) fn grid_selection_arrow(key_code: u16, mods: Modifiers) -> Option<SelectionMove> {
    if !mods.shift || mods.control || mods.option || mods.command {
        return None;
    }
    match key_code {
        keys::vk::LEFT => Some(SelectionMove::Left),
        keys::vk::RIGHT => Some(SelectionMove::Right),
        keys::vk::UP => Some(SelectionMove::Up),
        keys::vk::DOWN => Some(SelectionMove::Down),
        _ => None,
    }
}

/// Shift-arrow gestures owned by the custom command input.
///
/// Control remains a terminal modifier, and Command+Option is reserved for pane
/// navigation rather than repurposed as text selection. The caller still asks the
/// renderer whether the dock owns input; outside it these keys continue down the
/// terminal encoding path.
pub(super) fn dock_selection_arrow(key_code: u16, mods: Modifiers) -> bool {
    if !mods.shift || mods.control || (mods.command && mods.option) {
        return false;
    }
    matches!(key_code, keys::vk::LEFT | keys::vk::RIGHT)
}

/// Shift has already armed the dock selection; the child must receive exactly the
/// modifiers the same cursor gesture has without Shift.
pub(super) fn dock_selection_terminal_modifiers(mut mods: Modifiers, armed: bool) -> Modifiers {
    if armed {
        mods.shift = false;
    }
    mods
}

/// What a font-size chord asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FontSizeChord {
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
#[cfg(test)]
pub(super) fn font_size_chord(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
) -> Option<FontSizeChord> {
    font_size_chord_for_layout(key_code, chars, mods, true)
}

pub(super) fn font_size_chord_for_layout(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    layout_uses_ascii_letters: bool,
) -> Option<FontSizeChord> {
    if !mods.command || mods.control || mods.option {
        return None;
    }
    match keys::shortcut_ascii_for_layout(key_code, chars, layout_uses_ascii_letters) {
        Some('=') => Some(FontSizeChord::Grow),
        Some('-') => Some(FontSizeChord::Shrink),
        Some('0') => Some(FontSizeChord::Reset),
        _ => None,
    }
}

/// `⌘⇧↩` — Warp's Toggle Maximize Active Pane, and nothing else.
pub(super) fn is_maximize_chord(key_code: u16, mods: Modifiers) -> bool {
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
pub(super) fn tab_step(key_code: u16, mods: Modifiers) -> Option<isize> {
    if key_code != keys::vk::TAB || !mods.control || mods.command || mods.option {
        return None;
    }
    Some(if mods.shift { -1 } else { 1 })
}

/// `⌘⇧]` (1) and `⌘⇧[` (-1). One predicate for the claim and `on_key`, so a claimed chord
/// always runs; AppKit reports it as `}`/`{`, hence the Shift fold.
pub(super) fn tab_bracket_step(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    layout_uses_ascii_letters: bool,
) -> Option<isize> {
    if !mods.command || !mods.shift || mods.control || mods.option {
        return None;
    }
    match keys::shortcut_key_for_layout(key_code, chars, layout_uses_ascii_letters, true) {
        Some(']') => Some(1),
        Some('[') => Some(-1),
        _ => None,
    }
}

/// Which tab `⌘1`…`⌘9` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TabTarget {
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
/// ASCII layout text remains authoritative, so the number row and numeric keypad both
/// work. A non-Roman layout falls back to the physical ANSI digit, like the letter
/// shortcuts. Any other modifier makes it a different chord — `⇧⌘1` is not this, and
/// `⌥⌘1` is not either.
pub(super) fn goto_tab(key_code: u16, chars: &str, mods: Modifiers) -> Option<TabTarget> {
    if !mods.command || mods.control || mods.option || mods.shift {
        return None;
    }
    match keys::shortcut_ascii(key_code, chars) {
        Some('9') => Some(TabTarget::Last),
        // `⌘0` is the font-size reset and is checked well before this; it is excluded
        // here too so the two can never depend on the order they are tested in.
        Some(digit @ '1'..='8') => Some(TabTarget::Index(digit as usize - '1' as usize)),
        _ => None,
    }
}

/// A pane's rectangle as `[x, y, width, height]` in the window's own coordinate space,
/// which is y-up. A pane's `frame` is in its parent split's space and nested splits do not
/// share one, so the caller converts before asking.
pub(super) type PaneRect = [f64; 4];

/// Whether a pane reaches the content view's top edge and therefore owns the window
/// header. Rectangles are in AppKit's window coordinates, where y grows upward.
pub(super) fn pane_owns_header(pane: PaneRect, content: PaneRect) -> bool {
    const EDGE_TOLERANCE_POINTS: f64 = 1.0;
    let pane_top = pane[1] + pane[3];
    let content_top = content[1] + content[3];
    (pane_top - content_top).abs() <= EDGE_TOLERANCE_POINTS
}

/// Whether this pane owns the window-level controls drawn over the shared header.
///
/// Every pane touching the top still reserves and paints the header band so terminal
/// content starts on the same row. Only the top-right leaf owns controls such as Settings:
/// a vertical split must not turn one window header into one header per pane.
pub(super) fn pane_owns_header_controls(pane: PaneRect, content: PaneRect) -> bool {
    const EDGE_TOLERANCE_POINTS: f64 = 1.0;
    let pane_right = pane[0] + pane[2];
    let content_right = content[0] + content[2];
    pane_owns_header(pane, content) && (pane_right - content_right).abs() <= EDGE_TOLERANCE_POINTS
}

/// Half a point: below the width of the thinnest divider AppKit draws, and above the
/// rounding `adjustSubviews` leaves in a frame.
pub(super) const PANE_EDGE_TOLERANCE_POINTS: f64 = 0.5;

fn valid_pane_rect(rect: &PaneRect) -> bool {
    rect.iter().all(|value| value.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0
}

/// Ghostty's directional split navigation first keeps panes entirely on the requested
/// side, then picks the one whose top-left corner is nearest to the focused pane's
/// top-left corner. Window coordinates are y-up here, unlike Ghostty's view coordinates.
fn pane_lies_in_direction(from: &PaneRect, cand: &PaneRect, direction: FocusDirection) -> bool {
    let (fx0, fy0, fx1, fy1) = (from[0], from[1], from[0] + from[2], from[1] + from[3]);
    let (cx0, cy0, cx1, cy1) = (cand[0], cand[1], cand[0] + cand[2], cand[1] + cand[3]);
    match direction {
        FocusDirection::Left => cx1 <= fx0 + PANE_EDGE_TOLERANCE_POINTS,
        FocusDirection::Right => cx0 + PANE_EDGE_TOLERANCE_POINTS >= fx1,
        // Window coordinates are y-up, so an upper pane's bottom is above our top.
        FocusDirection::Up => cy0 + PANE_EDGE_TOLERANCE_POINTS >= fy1,
        FocusDirection::Down => cy1 <= fy0 + PANE_EDGE_TOLERANCE_POINTS,
    }
}

fn top_left_distance_squared(from: &PaneRect, cand: &PaneRect) -> f64 {
    let dx = cand[0] - from[0];
    let dy = (cand[1] + cand[3]) - (from[1] + from[3]);
    dx.mul_add(dx, dy * dy)
}

/// The pane a `⌘⌥` arrow moves the keyboard to, as an index into `rects`.
///
/// `⌘[`/`⌘]` can walk the pane list because a list has a next element. An arrow cannot:
/// "the pane to the left" is a question about rectangles, and under nested splits the
/// answer is not the neighbouring index. Pure over frames so it is testable without a
/// view, the way `split_placement` and `pane_removal` are.
///
/// This deliberately follows Ghostty's spatial rule: keep panes wholly in the requested
/// direction and choose the nearest top-left corner. It handles nested, asymmetric split
/// trees without coupling navigation to the tree shape. No wrap-around: `⌘[`/`⌘]` already
/// cover cycling.
pub(super) fn pane_in_direction(
    rects: &[PaneRect],
    focused: usize,
    direction: FocusDirection,
) -> Option<usize> {
    let from = rects.get(focused)?;
    if !valid_pane_rect(from) {
        return None;
    }
    rects
        .iter()
        .enumerate()
        .filter(|(index, cand)| {
            *index != focused
                && valid_pane_rect(cand)
                && pane_lies_in_direction(from, cand, direction)
        })
        .min_by(|(_, left), (_, right)| {
            top_left_distance_squared(from, left).total_cmp(&top_left_distance_squared(from, right))
        })
        .map(|(index, _)| index)
}

/// Every terminal under `view`, depth first.
///
/// A pane never contains a pane, so the walk stops at one. Depth-first order follows each
/// split from its leading child to its trailing child — left-to-right or top-to-bottom.
/// Directional navigation uses window-space rectangles instead, and `panes_in_tab`
/// sorts this traversal by pane creation sequence before previous/next navigation.
pub(super) fn collect_panes(view: &NSView, out: &mut Vec<Retained<TerminalView>>) {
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
pub(super) enum ScrollHistoryKey {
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
pub(super) fn scroll_history_key(key_code: u16, mods: Modifiers) -> Option<ScrollHistoryKey> {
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
pub(super) fn scroll_page_lines(grid_rows: u16) -> f64 {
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
pub(super) fn home_dir() -> Option<&'static str> {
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
pub(crate) fn folder_label<'a>(cwd: &'a str, home: Option<&str>) -> Option<&'a str> {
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

/// Best synchronous label for a tab whose shell has not started yet. An inherited or
/// explicit local directory uses the same compact folder tier as the later OSC/session
/// title path; an unknown/non-UTF-8 directory stays blank instead of flashing the product
/// fallback for one model-pump interval.
pub(crate) fn initial_directory_title(directory: Option<&std::path::Path>) -> String {
    directory
        .and_then(std::path::Path::to_str)
        .and_then(|cwd| folder_label(cwd, home_dir()))
        .unwrap_or("")
        .to_owned()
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
pub(super) fn window_title<'a>(
    osc: Option<&'a str>,
    foreground: Option<&'a str>,
    folder: Option<&'a str>,
) -> &'a str {
    tab_title(osc, foreground, folder).unwrap_or(DEFAULT_TITLE)
}

/// A label backed by terminal state rather than the product fallback. Pending custom tabs
/// keep their synchronous path/blank label until this returns something real, preventing a
/// one-pump `Metalterm` flash before OSC/cwd state arrives.
pub(super) fn tab_title<'a>(
    osc: Option<&'a str>,
    foreground: Option<&'a str>,
    folder: Option<&'a str>,
) -> Option<&'a str> {
    let named = |s: Option<&'a str>| s.map(str::trim).filter(|t| !t.is_empty());
    named(osc)
        .or_else(|| named(foreground))
        .or_else(|| named(folder))
}

/// What a pane does about the window's title on one pump.
///
/// Split out of the AppKit call because that call cannot be tested — an `NSWindow` needs a
/// `MainThreadMarker` and the harness runs on worker threads — and because `Unchanged` is
/// the whole performance argument: `setTitle:` is an ObjC message that can lay out a tab
/// bar, and it must not run on a pump that has nothing new to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TitleUpdate<'a> {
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
pub(super) fn title_update<'a>(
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
pub(super) fn divider_position(total: f64, panes: usize, thickness: f64, index: usize) -> f64 {
    let gaps = panes.saturating_sub(1) as f64;
    let pane = (total - gaps * thickness) / panes.max(1) as f64;
    (index + 1) as f64 * pane + index as f64 * thickness
}

/// One split's dividers as a maximize found them.
pub(super) struct SavedSplit {
    /// The split itself, so the restore puts these back on the view they came off rather
    /// than on whatever a second walk finds in that position.
    pub(super) split: Retained<NSSplitView>,

    /// Absolute positions along the split's axis, one per divider.
    pub(super) positions: Vec<f64>,

    /// The split's own length when they were taken, so a window resized in the meantime
    /// restores the same *proportions* rather than the same points.
    pub(super) total: f64,
}

/// A split's length along its own axis.
pub(super) fn split_length(split: &NSSplitView) -> f64 {
    let bounds = split.bounds();
    if split.isVertical() {
        bounds.size.width
    } else {
        bounds.size.height
    }
}

/// Where each divider sits now: the trailing edge of the pane before it. The split is
/// flipped, so this counts from the origin on both axes.
pub(super) fn divider_positions(split: &NSSplitView) -> Vec<f64> {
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
pub(super) fn maximized_divider_position(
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
pub(super) fn maximize_moves(
    total: f64,
    panes: usize,
    thickness: f64,
    target: usize,
) -> Vec<(usize, f64)> {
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
pub(super) const RESIZE_SPLIT_STEP_POINTS: f64 = 10.0;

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
pub(super) fn divider_move(
    positions: &[f64],
    pane: usize,
    step: f64,
    total: f64,
) -> Option<(usize, f64)> {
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
pub(super) fn equalize_moves(total: f64, panes: usize, thickness: f64) -> Vec<f64> {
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
pub(super) fn settle_dividers(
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
pub(super) fn even_dividers(split: &NSSplitView) {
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
mod prompt_click_tests {
    use super::*;

    fn key_event(key_code: u16, chars: &str, flags: NSEventModifierFlags) -> Retained<NSEvent> {
        let chars = NSString::from_str(chars);
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::ZERO,
            flags,
            0.0,
            0,
            None,
            &chars,
            &chars,
            false,
            key_code,
        )
        .expect("AppKit refused a synthetic key event")
    }

    #[test]
    fn overlay_key_translation_separates_shortcuts_from_typed_text() {
        let russian_k = key_event(keys::vk::K, "л", NSEventModifierFlags::Command);
        assert_eq!(overlay_key_of(&russian_k), Some(mt_gpu::Key::Char('k')));

        let typed_russian_k = key_event(keys::vk::K, "л", NSEventModifierFlags::empty());
        assert_eq!(
            overlay_key_of(&typed_russian_k),
            Some(mt_gpu::Key::Char('л'))
        );

        let dvorak_t = key_event(keys::vk::K, "t", NSEventModifierFlags::Command);
        assert_eq!(overlay_key_of(&dvorak_t), Some(mt_gpu::Key::Char('t')));

        let russian_grave = key_event(keys::vk::GRAVE, "]", NSEventModifierFlags::Command);
        assert_eq!(
            overlay_key_of_layout(&russian_grave, false),
            Some(mt_gpu::Key::Char('`'))
        );
    }

    #[test]
    fn only_a_first_unmodified_click_arms_cursor_movement() {
        assert!(prompt_click_armed(1, NSEventModifierFlags::CapsLock));
        assert!(!prompt_click_armed(2, NSEventModifierFlags::empty()));
        for modifier in [
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Control,
            NSEventModifierFlags::Option,
            NSEventModifierFlags::Command,
        ] {
            assert!(!prompt_click_armed(1, modifier));
        }
    }

    #[test]
    fn text_cursor_policy_matches_pointer_ownership() {
        assert_eq!(
            text_cursor_policy(false, true, false),
            TextCursorPolicy {
                grid: true,
                dock: true
            }
        );
        assert_eq!(
            text_cursor_policy(false, true, true),
            TextCursorPolicy {
                grid: false,
                dock: true
            },
            "child mouse reporting stole the terminal-owned dock"
        );
        assert_eq!(
            text_cursor_policy(true, true, false),
            TextCursorPolicy {
                grid: false,
                dock: false
            },
            "an overlay advertised the obscured text behind it"
        );
    }

    #[test]
    fn device_cursor_rect_flips_and_scales_once() {
        let rect = device_rect_in_view(400.0, 2.0, [20.0, 40.0, 200.0, 60.0]);
        assert_eq!(rect.origin, NSPoint::new(10.0, 350.0));
        assert_eq!(rect.size, NSSize::new(100.0, 30.0));
    }

    #[test]
    fn device_cursor_hit_rect_is_half_open() {
        let rect = [20.0, 40.0, 200.0, 60.0];
        assert!(device_rect_contains(rect, [20.0, 40.0]));
        assert!(device_rect_contains(rect, [219.999, 99.999]));
        assert!(!device_rect_contains(rect, [220.0, 50.0]));
        assert!(!device_rect_contains(rect, [50.0, 100.0]));
        assert!(!device_rect_contains(rect, [19.999, 50.0]));
        assert!(!device_rect_contains(rect, [50.0, 39.999]));
    }
}
