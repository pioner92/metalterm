//! `⌘,` — the settings window (`SETTINGS.md` §1).
//!
//! Settings belong to the application, so this is one window for the process, not one
//! panel per session. It holds a [`Renderer`] that is never given a child: every
//! `self.session` site in that type is `Option`-guarded and `start_session` is opt-in, so
//! a session-less renderer is a quiet one that still owns the whole encode path.
//!
//! The view below is [`TerminalView`](crate::view::TerminalView) minus everything a
//! session needs — no pty, no selection, no mouse reporting, no input method, no bring-up
//! instrumentation — and minus the pacer: a terminal's pacer tracks a feed, and there is
//! no feed here. It presents when something changed or something is still moving, and
//! otherwise not at all.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSEvent, NSScreen, NSView, NSWindow, NSWindowStyleMask,
    NSWindowTabbingMode,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString,
};
use objc2_quartz_core::{
    CALayer, CAMetalDisplayLink, CAMetalDisplayLinkDelegate, CAMetalDisplayLinkUpdate,
    CAMetalLayer, CATransaction,
};

use mt_gpu::Renderer;
use mt_gpu::grid::UI_BASE_SCALE;

use crate::view::{configure_layer, current_time, display_frame_delta, guard, is_window_visible};

/// §2's frame — 1180 × 800, the cap `PANEL_MAX_W_PT` and `PANEL_MAX_H_PT` used to hold.
///
/// A maximum as well as a default: the content column is
/// `repeat(auto-fit, minmax(300px, 1fr))`, so a window dragged wider would keep adding
/// columns past the layout the design specifies.
///
/// **In the design's own units, not in points.** See [`content_box`].
const DESIGN_SIZE: NSSize = NSSize::new(1180.0, 800.0);
/// The sidebar's 196 pt plus one 300 pt cell and the content padding, rounded up.
const DESIGN_MIN: NSSize = NSSize::new(640.0, 420.0);

/// The window's content box in points, for a UI scale.
///
/// The screen draws every measurement at `zoom × UI_BASE_SCALE`, so a box fixed in points
/// shows *less* of §2's layout the further the user zooms in. Measured at a 1180 × 800
/// point window: 667 of §2's 800 points at 1.0×, 513 at 1.3× — and the content grid had
/// collapsed from two columns to one by 1.15×, doubling the document's length. Sizing the
/// box in the same units the content is drawn in keeps the amount of layout constant and
/// lets the window grow instead of the layout shrinking.
///
/// Clamped to the screen: at 1.3× the box wants 1841 points of width, which no laptop
/// panel has. There the layout gives a column back, and that is the honest outcome — the
/// alternative is a window that does not fit on screen.
fn content_box(zoom: f64, screen: Option<&NSScreen>) -> (NSSize, NSSize) {
    let units = zoom * UI_BASE_SCALE;
    let visible = screen.map_or(NSSize::new(f64::MAX, f64::MAX), |s| s.visibleFrame().size);
    let max = NSSize::new(
        (DESIGN_SIZE.width * units).min(visible.width),
        (DESIGN_SIZE.height * units).min(visible.height),
    );
    // Never above `max`: AppKit takes a minimum larger than the maximum literally and the
    // window becomes unresizable at the wrong size.
    let min = NSSize::new(
        (DESIGN_MIN.width * units).min(max.width),
        (DESIGN_MIN.height * units).min(max.height),
    );
    (min, max)
}

thread_local! {
    /// The one settings window. `⌘,` focuses it rather than opening a second: a screen
    /// that edits one file must not be openable twice.
    static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

/// Opens the settings window, or brings the open one forward.
/// Opens the settings window.
///
/// `MT_SETTINGS_UI=metal` picks the Metal screen instead, so the two can be compared
/// side by side while the AppKit one is being judged. Both are wired; only one opens.
pub(crate) fn open_or_focus(mtm: MainThreadMarker) {
    if std::env::var_os("MT_SETTINGS_UI").is_some_and(|v| v == "metal") {
        open_metal(mtm);
    } else {
        crate::settings_ui::open_or_focus(mtm);
    }
}

fn open_metal(mtm: MainThreadMarker) {
    if let Some(window) = WINDOW.with_borrow(|slot| slot.clone()) {
        window.makeKeyAndOrderFront(None);
        return;
    }
    let Some(ctx) = crate::app::context() else {
        return;
    };
    // The window is not on screen yet, so take the main screen's scale, as `app::run`
    // does. `viewDidChangeBackingProperties` corrects it if it lands elsewhere.
    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |s| s.backingScaleFactor());
    let mut renderer = match Renderer::new(ctx, scale) {
        Ok(renderer) => renderer,
        Err(error) => {
            eprintln!("metalterm: cannot open settings: {error}");
            return;
        }
    };
    renderer.become_settings_screen();

    let screen = NSScreen::mainScreen(mtm);
    let (min, max) = content_box(renderer.ui_zoom, screen.as_deref());
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), max);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // Empty on purpose. §2's titlebar is drawn — the word and the file path — and a native
    // title on top of it is the same window saying its name twice.
    window.setTitle(&NSString::from_str(""));
    window.setTitlebarAppearsTransparent(true);
    window.setContentMinSize(min);
    window.setContentMaxSize(max);
    // Never a tab: it is not a terminal, and joining that group would put a settings
    // screen behind a terminal's tab bar.
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    unsafe { window.setReleasedWhenClosed(false) };
    // One window, so one fixed name — the slot recycling in `app.rs` exists only because
    // terminals come in unbounded numbers.
    let name = NSString::from_str("metalterm-settings");
    let restored = window.setFrameAutosaveName(&name) && window.setFrameUsingName(&name);
    window.setRestorable(true);

    let view = SettingsView::new(mtm, frame, renderer);
    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));
    // Centring a restored window throws the restore away — measured on the terminal
    // window, where the size came back and the origin did not.
    if !restored {
        window.center();
    }
    window.makeKeyAndOrderFront(None);
    view.start_display_link();

    WINDOW.with_borrow_mut(|slot| *slot = Some(window));
}

/// Called from the view's `windowWillClose:`, so `⌘,` opens a fresh one afterwards.
fn forget() {
    WINDOW.with_borrow_mut(|slot| *slot = None);
}

/// Whether `on_frame` should skip its work entirely because another window fully
/// covers this one — `SESSION.md`'s "an idle terminal uploads nothing" applies just as
/// much to a window nobody can see.
///
/// This asks the same AppKit question `view.rs`'s occlusion gate does
/// (`is_window_visible`), but not through `Pacer::set_occluded`: this window's module
/// doc explains why it carries no pacer at all — there is no PTY feed to keep one
/// honest. No window yet (`None`, e.g. before the first `viewDidMoveToWindow`) is not
/// occluded — `on_frame`'s own `iv.sized` gate already covers that case.
fn skip_frame_for_occlusion(window: Option<&NSWindow>) -> bool {
    window.is_some_and(|window| !is_window_visible(window))
}

pub struct Ivars {
    layer: Retained<CAMetalLayer>,
    renderer: RefCell<Renderer>,
    last_timestamp: Cell<f64>,
    /// Set once the layer has a non-zero drawable size.
    sized: Cell<bool>,
    link: RefCell<Option<Retained<CAMetalDisplayLink>>>,
    /// Set by every input that can have changed the screen, and by a resize.
    ///
    /// The frame callback presents only when this or an unfinished animation says there is
    /// something new. A settled settings screen must not hold a 120 Hz link busy, and
    /// unlike a terminal there is no feed for a pacer to track.
    dirty: Cell<bool>,
    /// The UI scale the window was last sized for. Compared after every input, because
    /// `UI scale` is a row on this very screen: changing it has to resize the window that
    /// is showing it, or the box and its contents drift apart again.
    sized_for_zoom: Cell<f64>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate, and this type has no
    // Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsView"]
    #[ivars = Ivars]
    pub struct SettingsView;

    impl SettingsView {
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            self.ivars().layer.clone().into_super()
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            guard("keyDown:", || {
                let Some(key) = crate::view::overlay_key_of(event) else {
                    return;
                };
                // `esc` closes the window. There is no panel to dismiss any more, and a
                // key that did nothing at all would be the one place this screen stopped
                // behaving like a window.
                if key == mt_gpu::Key::Escape {
                    if let Some(window) = self.window() {
                        window.performClose(None);
                    }
                    return;
                }
                let mods = crate::view::overlay_mods_of(event);
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .settings_key(key, mods, current_time());
                self.after_input();
            });
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("mouseDown:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .settings_click(self.device_point(point), current_time());
                self.after_input();
            });
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            guard("scrollWheel:", || {
                let raw = event.scrollingDeltaY();
                if raw == 0.0 {
                    return;
                }
                // The two rates `TerminalView::scrollWheel:` uses: a trackpad delivers
                // precise deltas, a wheel delivers notches.
                let lines = if event.hasPreciseScrollingDeltas() {
                    raw / 16.0
                } else {
                    raw * crate::view::SCROLL_LINES_PER_NOTCH
                };
                self.ivars()
                    .renderer
                    .borrow_mut()
                    .settings_scroll(lines, current_time());
                self.after_input();
            });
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

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            guard("viewDidMoveToWindow", || {
                let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
                self.resize_drawable();
                self.observe_window();
            });
        }

        #[unsafe(method(windowStateChanged:))]
        fn window_state_changed(&self, _note: &NSNotification) {
            // A move between displays can change the panel's rate, and becoming key is a
            // reason to repaint.
            guard("windowStateChanged:", || {
                self.sync_frame_rate_range();
                self.ivars().dirty.set(true);
            });
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            guard("windowWillClose:", || {
                if let Some(link) = self.ivars().link.borrow_mut().take() {
                    link.invalidate();
                }
                unsafe { NSNotificationCenter::defaultCenter().removeObserver(self.as_ref()) };
                forget();
            });
        }

        /// So the menu item stays live while this window is key and no terminal is open.
        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            guard("openSettings:", || {
                if let Some(window) = self.window() {
                    window.makeKeyAndOrderFront(None);
                }
            });
        }
    }

    unsafe impl CAMetalDisplayLinkDelegate for SettingsView {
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

impl SettingsView {
    fn new(mtm: MainThreadMarker, frame: NSRect, renderer: Renderer) -> Retained<Self> {
        let layer = CAMetalLayer::new();
        configure_layer(&layer, &renderer.gpu().device);
        let zoom = renderer.ui_zoom;
        let this = Self::alloc(mtm).set_ivars(Ivars {
            layer,
            renderer: RefCell::new(renderer),
            last_timestamp: Cell::new(0.0),
            sized: Cell::new(false),
            link: RefCell::new(None),
            dirty: Cell::new(true),
            sized_for_zoom: Cell::new(zoom),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setWantsLayer(true);
        this
    }

    fn device_point(&self, point: NSPoint) -> [f64; 2] {
        let scale = self
            .window()
            .map_or(2.0, |window| window.backingScaleFactor());
        [
            point.x * scale,
            (self.bounds().size.height - point.y) * scale,
        ]
    }

    /// What every input does afterwards: tell the terminals to re-read, then ask for a
    /// frame. The renderer's borrow is taken and dropped inside the condition, because the
    /// broadcast re-enters every view.
    fn after_input(&self) {
        if self.ivars().renderer.borrow_mut().took_setting_change() {
            crate::app::broadcast_settings();
            self.sync_zoom();
        }
        self.ivars().dirty.set(true);
    }

    /// Resizes the window when the `UI scale` row on this screen changes.
    ///
    /// The renderer has already applied the new scale to itself, so the content is drawn
    /// at the new size on the next frame; without this the box stays where it was and the
    /// two drift apart exactly the way a box fixed in points did.
    ///
    /// The window keeps the fraction of its box it was using, so a user who had dragged it
    /// smaller does not get it thrown back to full size by touching an unrelated row.
    fn sync_zoom(&self) {
        let zoom = self.ivars().renderer.borrow().ui_zoom;
        let previous = self.ivars().sized_for_zoom.get();
        if (zoom - previous).abs() < f64::EPSILON {
            return;
        }
        self.ivars().sized_for_zoom.set(zoom);
        let Some(window) = self.window() else { return };
        let (min, max) = content_box(zoom, window.screen().as_deref());
        let (old_min, old_max) = content_box(previous, window.screen().as_deref());
        let current = self.bounds().size;
        // Where the window sat between its old bounds, kept across the change.
        let fraction = |now: f64, lo: f64, hi: f64| {
            if hi - lo <= f64::EPSILON {
                1.0
            } else {
                ((now - lo) / (hi - lo)).clamp(0.0, 1.0)
            }
        };
        let fx = fraction(current.width, old_min.width, old_max.width);
        let fy = fraction(current.height, old_min.height, old_max.height);

        // Order matters: a new maximum below the current size is refused while the old
        // minimum is still in force, and vice versa.
        window.setContentMinSize(NSSize::new(0.0, 0.0));
        window.setContentMaxSize(NSSize::new(f64::MAX, f64::MAX));
        window.setContentSize(NSSize::new(
            (min.width + fx * (max.width - min.width)).round(),
            (min.height + fy * (max.height - min.height)).round(),
        ));
        window.setContentMinSize(min);
        window.setContentMaxSize(max);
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
        // One CATransaction with actions disabled, so the drawable resize does not get an
        // implicit animation (RENDERER §9.3).
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        iv.layer.setContentsScale(scale);
        iv.layer.setDrawableSize(px);
        CATransaction::commit();
        iv.sized.set(true);
        iv.renderer.borrow_mut().resize(px.width, px.height, scale);
        iv.dirty.set(true);
    }

    /// Starts the frame loop. Must be called **after** the window is on screen: a
    /// `CAMetalDisplayLink` created before the layer has a display binds to none and never
    /// fires.
    fn start_display_link(&self) {
        let iv = self.ivars();
        if iv.link.borrow().is_some() || self.window().is_none() {
            return;
        }
        let link = CAMetalDisplayLink::initWithMetalLayer(CAMetalDisplayLink::alloc(), &iv.layer);
        let delegate: &ProtocolObject<dyn CAMetalDisplayLinkDelegate> =
            ProtocolObject::from_ref(self);
        link.setDelegate(Some(delegate));
        link.setPreferredFrameLatency(1.0);
        *iv.link.borrow_mut() = Some(link.clone());
        self.sync_frame_rate_range();
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
    }

    /// Asks the link for the rate of the display the window is on.
    ///
    /// No `frame_cap`: that setting is a terminal's, and a screen that presents only on a
    /// change has nothing to cap.
    fn sync_frame_rate_range(&self) {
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
        link.setPreferredFrameRateRange(objc2_quartz_core::CAFrameRateRange {
            minimum: 30.0_f32.min(panel),
            maximum: panel,
            preferred: panel,
        });
    }

    fn observe_window(&self) {
        let center = NSNotificationCenter::defaultCenter();
        // `viewDidMoveToWindow` can fire more than once and registrations stack.
        unsafe { center.removeObserver(self.as_ref()) };
        let Some(window) = self.window() else { return };
        for name in [
            "NSWindowDidBecomeKeyNotification",
            "NSWindowDidChangeScreenNotification",
            "NSWindowDidChangeOcclusionStateNotification",
            "NSWindowWillCloseNotification",
        ] {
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
    }

    fn on_frame(&self, update: &CAMetalDisplayLinkUpdate) {
        let iv = self.ivars();
        if !iv.sized.get() {
            return;
        }
        // Occlusion beats moving/dirty, checked first and on its own: a window another
        // window fully covers has nowhere to put the frame, so nothing else this tick —
        // not even advancing the overlay's own animation clock — is worth computing.
        if skip_frame_for_occlusion(self.window().as_deref()) {
            return;
        }
        let now = update.targetPresentationTimestamp();
        let previous = iv.last_timestamp.replace(now);
        let frame_dt = display_frame_delta(previous, now, 1.0 / 60.0);

        let mut renderer = iv.renderer.borrow_mut();
        let moving = renderer.advance_overlay(frame_dt, now);
        // The whole reason this window does not borrow the terminal's pacer: there is no
        // feed to keep it honest, so "nothing changed" is the only thing worth asking.
        if !moving && !iv.dirty.replace(false) {
            return;
        }
        let Some(cpu_start) = renderer.prepare_frame(now, frame_dt) else {
            return;
        };
        let drawable = update.drawable();
        // The link owns this drawable, so the command buffer presents it. The settings
        // window has no grid to reflow and never stands its link down.
        renderer.encode_frame(now, cpu_start, &drawable, mt_gpu::Present::OnCommandBuffer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one branch of `skip_frame_for_occlusion` testable without a live `NSWindow`
    /// (constructing one needs `MainThreadMarker`, which the `cargo test` harness cannot
    /// provide — it runs every test on a worker thread, never the process's actual main
    /// thread; `view.rs`'s own `is_window_visible` gate has the same gap and no test of
    /// its own). Before `viewDidMoveToWindow` first runs, `self.window()` is `None`, and
    /// that must not read as occluded — `iv.sized` is what gates an unattached view, not
    /// this check.
    #[test]
    fn no_window_yet_is_not_treated_as_occluded() {
        assert!(!skip_frame_for_occlusion(None));
    }
}
