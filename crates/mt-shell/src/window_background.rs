//! Stable terminal-window content and its optional system background blur.
//!
//! A terminal window owns exactly one [`WindowContentView`] for its lifetime. The pane
//! root (`TerminalView` or the outer `NSSplitView`) is replaced inside it, so split
//! operations never replace `NSWindow.contentView`. macOS normally applies the requested
//! radius once at the WindowServer boundary; an AppKit backdrop exists only as a graceful
//! fallback if the private compositor symbol is absent.

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSColor, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowButton,
    NSWindowOrderingMode, NSWindowWillCloseNotification, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{MainThreadMarker, NSNotification, NSNotificationCenter, NSPoint, NSRect};

use crate::view::guard;

pub struct Ivars {
    root: RefCell<Option<Retained<NSView>>>,
    backdrop: RefCell<Option<Retained<NSVisualEffectView>>>,
    requested: Cell<Option<BackgroundInputs>>,
    applied_radius: Cell<u32>,
    retry_pending: Cell<bool>,
    surface: Cell<Option<WindowSurface>>,
    shadow_suppressed: Cell<bool>,
    shadow_opacity: Cell<f64>,
    shadow_opaque: Cell<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowSurface {
    Opaque,
    Clear,
    Accessibility(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BackgroundInputs {
    blur_radius: u32,
    opacity: f64,
    theme_bg: u32,
}

type CgsConnectionId = u32;
type CgsDefaultConnectionForThread = unsafe extern "C" fn() -> CgsConnectionId;
type CgsSetWindowBackgroundBlurRadius = unsafe extern "C" fn(CgsConnectionId, u32, u32) -> i32;

#[derive(Clone, Copy)]
struct CgsBlurApi {
    connection: CgsDefaultConnectionForThread,
    set_radius: CgsSetWindowBackgroundBlurRadius,
}

static CGS_BLUR_API: OnceLock<Result<CgsBlurApi, CgsBlurError>> = OnceLock::new();

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTTerminalWindowContent"]
    #[ivars = Ivars]
    pub struct WindowContentView;

    impl WindowContentView {
        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            guard("window content viewDidMoveToWindow", || {
                let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
                self.observe_window_close();
                // Forced because a content view moved to another NSWindow must configure
                // that window even when its requested settings equal the old one's.
                self.sync_from_settings_forced();
            });
        }

        #[unsafe(method(accessibilityDisplayOptionsDidChange:))]
        fn accessibility_display_options_did_change(&self, _note: &NSNotification) {
            guard("accessibility display options changed", || {
                // The three file inputs did not change; the workspace value did. Bypass
                // the ordinary per-window broadcast cache for this notification.
                self.sync_from_settings_forced();
            });
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            guard("terminal window content close", || {
                // NSWorkspace notifications use its dedicated centre. Apple explicitly
                // says a registration on another centre never receives accessibility
                // display changes, so tear down both registrations symmetrically.
                unsafe {
                    NSWorkspace::sharedWorkspace()
                        .notificationCenter()
                        .removeObserver(self.as_ref());
                    NSNotificationCenter::defaultCenter().removeObserver(self.as_ref());
                }
            });
        }
    }
);

impl WindowContentView {
    fn new(mtm: MainThreadMarker, frame: NSRect, root: &NSView) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            root: RefCell::new(None),
            backdrop: RefCell::new(None),
            requested: Cell::new(None),
            applied_radius: Cell::new(0),
            retry_pending: Cell::new(false),
            surface: Cell::new(None),
            shadow_suppressed: Cell::new(false),
            shadow_opacity: Cell::new(1.0),
            shadow_opaque: Cell::new(true),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setAutoresizesSubviews(true);
        fit(root, this.bounds());
        this.addSubview(root);
        *this.ivars().root.borrow_mut() = Some(root.retain());

        let workspace = NSWorkspace::sharedWorkspace();
        unsafe {
            workspace
                .notificationCenter()
                .addObserver_selector_name_object(
                    &this,
                    sel!(accessibilityDisplayOptionsDidChange:),
                    Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                    Some(&workspace),
                );
        }
        this
    }

    fn observe_window_close(&self) {
        let center = NSNotificationCenter::defaultCenter();
        unsafe {
            center.removeObserver_name_object(
                self.as_ref(),
                Some(NSWindowWillCloseNotification),
                None,
            );
        }
        if let Some(window) = self.window() {
            unsafe {
                center.addObserver_selector_name_object(
                    self.as_ref(),
                    sel!(windowWillClose:),
                    Some(NSWindowWillCloseNotification),
                    Some(&window),
                );
            }
        }
    }

    fn pane_root(&self) -> Option<Retained<NSView>> {
        self.ivars().root.borrow().clone()
    }

    /// Installs a new outer pane root while both old and new roots still belong to this
    /// window. The caller then moves the old root into the new split, or the survivor out
    /// of the old split, without any terminal seeing `window == nil`.
    fn stage_pane_root(&self, root: &NSView) {
        let previous = self.pane_root();
        fit(root, self.bounds());
        self.addSubview_positioned_relativeTo(
            root,
            NSWindowOrderingMode::Above,
            previous.as_deref(),
        );
        *self.ivars().root.borrow_mut() = Some(root.retain());
    }

    fn sync_from_settings(&self) {
        self.sync_from_settings_inner(false);
    }

    fn sync_from_settings_forced(&self) {
        self.sync_from_settings_inner(true);
    }

    fn sync_from_settings_inner(&self, force: bool) {
        self.sync_inputs(background_inputs(), force);
    }

    fn sync_inputs(&self, inputs: BackgroundInputs, force: bool) {
        // Slider previews, full settings broadcasts and lifecycle callbacks can converge
        // on the same window request. Return before asking NSWorkspace or touching AppKit;
        // a failed private transition deliberately bypasses the cache so a later turn can
        // retry it.
        if !force
            && !self.ivars().retry_pending.get()
            && self.ivars().requested.get() == Some(inputs)
        {
            return;
        }
        if self.window().is_none() {
            return;
        }
        self.ivars().requested.set(Some(inputs));
        self.sync(inputs.blur_radius, inputs.opacity, inputs.theme_bg);
    }

    fn sync(&self, blur_radius: u32, opacity: f64, theme_bg: u32) {
        let reduce_transparency =
            NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
        let Some(window) = self.window() else { return };
        let opaque_fallback = reduce_transparency && opacity < 1.0;
        let opaque = opacity >= 1.0 || opaque_fallback;
        let surface = if opaque_fallback {
            WindowSurface::Accessibility(theme_bg)
        } else if opaque {
            WindowSurface::Opaque
        } else {
            WindowSurface::Clear
        };
        // These properties belong to the window and change less often than settings are
        // broadcast. Keep repeated syncs from sending redundant Objective-C messages.
        if self.ivars().surface.replace(Some(surface)) != Some(surface) {
            window.setOpaque(opaque);
            let colour = match surface {
                WindowSurface::Accessibility(background) => packed_colour(background),
                WindowSurface::Opaque => NSColor::windowBackgroundColor(),
                WindowSurface::Clear => NSColor::clearColor(),
            };
            window.setBackgroundColor(Some(&colour));
        }

        // Zero, Reduce Transparency, and fully opaque windows all converge on the same
        // Off path. A fresh Off window does not even initialize the lazy symbol table.
        let effective_radius = if opaque || blur_radius == 0 {
            0
        } else {
            blur_radius
        };
        let blur_active = self.apply_radius(&window, effective_radius);
        // The private blur region is rectangular even though AppKit's actual window
        // surface is rounded. Letting WindowServer derive a shadow from that region draws
        // a square one-pixel rim through all four transparent corners. Disable only that
        // shadow while a visible blur is actually active; Off restores AppKit's normal
        // rounded shadow after WindowServer confirms the zero-radius transition.
        let suppress_shadow = blur_active && !opaque;
        let shadow_opacity_changed = self.ivars().shadow_opacity.replace(opacity) != opacity;
        let shadow_opaque_changed = self.ivars().shadow_opaque.replace(opaque) != opaque;
        let shadow_surface_changed = shadow_opacity_changed || shadow_opaque_changed;
        if self.ivars().shadow_suppressed.replace(suppress_shadow) != suppress_shadow {
            window.setHasShadow(!suppress_shadow);
            if !suppress_shadow {
                window.invalidateShadow();
            }
        } else if !suppress_shadow && shadow_surface_changed {
            window.invalidateShadow();
        }
    }

    /// Applies `radius` and reports whether either the private blur or its semantic
    /// fallback remains active. A failed zero-radius call deliberately reports the prior
    /// blur as active so callers do not expose its rectangular WindowServer shadow.
    fn apply_radius(&self, window: &NSWindow, radius: u32) -> bool {
        let previous = self.ivars().applied_radius.get();
        if radius == previous {
            if radius == 0 {
                self.remove_fallback();
            }
            self.ivars().retry_pending.set(false);
            return radius > 0;
        }
        // A semantic fallback has no numeric radius to update. Once installed, further
        // non-zero slider stops are no-ops instead of repeating a known-unavailable
        // private call.
        if radius > 0 && previous == 0 && self.ivars().backdrop.borrow().is_some() {
            self.ivars().retry_pending.set(false);
            return true;
        }

        if radius == 0 {
            self.remove_fallback();
            // Do not resolve either private symbol for a window that has always been Off.
            if previous == 0 {
                self.ivars().retry_pending.set(false);
                return false;
            }
            match set_private_radius(window, 0) {
                Ok(()) => {
                    self.ivars().applied_radius.set(0);
                    self.ivars().retry_pending.set(false);
                    false
                }
                Err(error) => {
                    self.ivars().retry_pending.set(true);
                    eprintln!("metalterm: could not disable window blur: {error:?}");
                    true
                }
            }
        } else {
            match set_private_radius(window, radius) {
                Ok(()) => {
                    self.ivars().applied_radius.set(radius);
                    self.ivars().retry_pending.set(false);
                    self.remove_fallback();
                }
                Err(error) => {
                    // If a prior private radius is still active, layering a semantic backdrop
                    // over it would double-blur the window. The fallback is only for windows
                    // on which the private path never succeeded.
                    if previous == 0 {
                        self.install_fallback();
                        // A persistent missing/private API has a stable semantic fallback;
                        // retrying every slider stop would add cost without changing output.
                        self.ivars().retry_pending.set(false);
                    } else {
                        // The old private radius is still active. Keep retrying the new
                        // request on later lifecycle/settings turns rather than declaring
                        // a visually stale radius settled.
                        self.ivars().retry_pending.set(true);
                    }
                    eprintln!("metalterm: private window blur unavailable: {error:?}");
                }
            }
            true
        }
    }

    fn install_fallback(&self) {
        let mut slot = self.ivars().backdrop.borrow_mut();
        let backdrop = slot.get_or_insert_with(|| {
            let view = NSVisualEffectView::initWithFrame(
                NSVisualEffectView::alloc(MainThreadMarker::new().expect("main thread")),
                self.bounds(),
            );
            view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            view.setState(NSVisualEffectState::Active);
            view.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
            fit(&view, self.bounds());
            if let Some(root) = self.pane_root() {
                self.addSubview_positioned_relativeTo(
                    &view,
                    NSWindowOrderingMode::Below,
                    Some(&root),
                );
            } else {
                self.addSubview(&view);
            }
            view
        });
        backdrop.setAlphaValue(1.0);
    }

    fn remove_fallback(&self) {
        if let Some(backdrop) = self.ivars().backdrop.borrow_mut().take() {
            backdrop.removeFromSuperview();
        }
    }
}

fn background_inputs() -> BackgroundInputs {
    let settings = mt_gpu::settings_store::shared();
    let settings = settings.borrow();
    let blur_radius = settings
        .get(mt_core::Field::BackgroundBlur)
        .as_int()
        .unwrap_or(0)
        .clamp(0, 64) as u32;
    let raw_opacity = settings
        .get(mt_core::Field::WindowOpacity)
        .as_float()
        .unwrap_or(1.0);
    let (min_opacity, max_opacity, _) = mt_core::settings::range(mt_core::Field::WindowOpacity);
    // Match Renderer::apply_setting at this AppKit boundary. TOML accepts NaN; leaving
    // it here would both make the surface ambiguous and defeat `BackgroundInputs`'
    // equality cache forever because NaN is unequal to itself.
    let opacity = if raw_opacity.is_finite() {
        raw_opacity.clamp(min_opacity, max_opacity)
    } else {
        max_opacity
    };
    let theme = settings
        .get(mt_core::Field::Theme)
        .as_text()
        .and_then(mt_gpu::settings_store::theme_by_key)
        .unwrap_or_else(mt_core::default_theme);
    BackgroundInputs {
        blur_radius,
        opacity,
        theme_bg: theme.bg,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CgsBlurError {
    FrameworkUnavailable,
    SymbolUnavailable,
    NoConnection,
    NoWindowNumber,
    CallFailed(i32),
}

fn set_private_radius(window: &NSWindow, radius: u32) -> Result<(), CgsBlurError> {
    let api = CGS_BLUR_API
        .get_or_init(load_cgs_blur_api)
        .as_ref()
        .map_err(|error| *error)?;
    let window_number = window.windowNumber();
    if window_number <= 0 {
        return Err(CgsBlurError::NoWindowNumber);
    }
    let connection = unsafe { (api.connection)() };
    if connection == 0 {
        return Err(CgsBlurError::NoConnection);
    }
    let error = unsafe { (api.set_radius)(connection, window_number as u32, radius.min(64)) };
    if error == 0 {
        Ok(())
    } else {
        Err(CgsBlurError::CallFailed(error))
    }
}

fn load_cgs_blur_api() -> Result<CgsBlurApi, CgsBlurError> {
    const RTLD_LAZY: c_int = 0x1;
    let handle = unsafe {
        dlopen(
            c"/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices"
                .as_ptr(),
            RTLD_LAZY,
        )
    };
    if handle.is_null() {
        return Err(CgsBlurError::FrameworkUnavailable);
    }

    unsafe fn symbol<T: Copy>(handle: *mut c_void, name: *const c_char) -> Option<T> {
        let pointer = unsafe { dlsym(handle, name) };
        (!pointer.is_null()).then(|| unsafe { std::mem::transmute_copy(&pointer) })
    }

    let connection = unsafe { symbol(handle, c"CGSDefaultConnectionForThread".as_ptr()) };
    let set_radius = unsafe { symbol(handle, c"CGSSetWindowBackgroundBlurRadius".as_ptr()) };
    let (Some(connection), Some(set_radius)) = (connection, set_radius) else {
        // `dlopen` increments the image's reference count even when a later lookup fails.
        // The successful path intentionally keeps it loaded for the function pointers;
        // the partial/future-OS path must give that reference back.
        let _ = unsafe { dlclose(handle) };
        return Err(CgsBlurError::SymbolUnavailable);
    };
    Ok(CgsBlurApi {
        connection,
        set_radius,
    })
}

fn fit(view: &NSView, bounds: NSRect) {
    view.setFrame(NSRect::new(NSPoint::ZERO, bounds.size));
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
}

fn packed_colour(packed: u32) -> Retained<NSColor> {
    let [r, g, b, _] = packed.to_be_bytes();
    let channel = |value| f64::from(value) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(r), channel(g), channel(b), 1.0)
}

/// Gives a terminal window its permanent content container.
pub fn install(window: &NSWindow, root: &NSView, mtm: MainThreadMarker) {
    let frame = NSRect::new(NSPoint::ZERO, root.frame().size);
    let content = WindowContentView::new(mtm, frame, root);
    window.setContentView(Some(&content));
    keep_titlebar_controls_above_content(window);
}

fn keep_titlebar_controls_above_content(window: &NSWindow) {
    // A non-layer-backed wrapper around a layer-backed full-size TerminalView can make
    // AppKit flatten the titlebar host below the terminal subtree. The buttons still exist
    // and remain accessible, but their pixels disappear. Raising the button's immediate
    // host is insufficient because it lives several levels below NSThemeFrame; raise the
    // existing top-level titlebar branch instead. No controls or per-frame work are added.
    let Some(button) = window.standardWindowButton(NSWindowButton::CloseButton) else {
        return;
    };
    let Some(content) = window.contentView() else {
        return;
    };
    // SAFETY: Both views are owned by this live window and the retained results keep each
    // ancestor alive throughout the synchronous traversal.
    let Some(frame_view) = (unsafe { content.superview() }) else {
        return;
    };
    let Some(mut titlebar_branch) = (unsafe { button.superview() }) else {
        return;
    };
    loop {
        // SAFETY: `titlebar_branch` is retained and still belongs to the live window.
        let Some(parent) = (unsafe { titlebar_branch.superview() }) else {
            return;
        };
        if std::ptr::eq(&*parent, &*frame_view) {
            break;
        }
        titlebar_branch = parent;
    }
    // Reorder the existing frame-view branch instead of allocating another persistent
    // Core Animation layer. This keeps the opaque/Off window hierarchy as cheap as it
    // was while ensuring a full-size Metal content view cannot cover the controls.
    frame_view.addSubview_positioned_relativeTo(
        &titlebar_branch,
        NSWindowOrderingMode::Above,
        None,
    );
}

/// The pane/split tree under the stable window container.
#[must_use]
pub fn pane_root(window: &NSWindow) -> Option<Retained<NSView>> {
    let content = window.contentView()?;
    content
        .downcast_ref::<WindowContentView>()
        .and_then(WindowContentView::pane_root)
        .or(Some(content))
}

/// Stages a new outer pane root without replacing `NSWindow.contentView`.
#[must_use]
pub fn stage_pane_root(window: &NSWindow, root: &NSView) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    content.stage_pane_root(root);
    true
}

/// Re-applies blur, opacity, tint, and the accessibility fallback to one window.
pub fn sync(window: &NSWindow) {
    if let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    {
        content.sync_from_settings();
    }
}

/// Re-applies the window-owned background state once per application window.
///
/// Non-terminal panels are intentionally included: their content view fails the cheap
/// class downcast in [`sync`] and returns. Walking AppKit's window list avoids collecting
/// and deduplicating one window pointer per live split pane on every slider step.
pub(crate) fn sync_all() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let mut inputs = None;
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        let Some(content) = window
            .contentView()
            .and_then(|view| view.downcast::<WindowContentView>().ok())
        else {
            continue;
        };
        let inputs = *inputs.get_or_insert_with(background_inputs);
        content.sync_inputs(inputs, false);
    }
}

/// Read-only effect state for focused AppKit tests and bring-up diagnostics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackdropSnapshot {
    pub installed: bool,
    pub count: usize,
    pub applied_radius: u32,
    pub private_api_initialized: bool,
    pub alpha: Option<f64>,
    pub material: Option<NSVisualEffectMaterial>,
    pub blending_mode: Option<NSVisualEffectBlendingMode>,
    pub state: Option<NSVisualEffectState>,
    pub reduce_transparency: bool,
}

#[must_use]
pub fn backdrop_snapshot(window: &NSWindow) -> BackdropSnapshot {
    let container = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok());
    let backdrop = container
        .as_ref()
        .and_then(|content| content.ivars().backdrop.borrow().clone());
    BackdropSnapshot {
        installed: container.is_some(),
        count: usize::from(backdrop.is_some()),
        applied_radius: container
            .as_ref()
            .map_or(0, |content| content.ivars().applied_radius.get()),
        private_api_initialized: CGS_BLUR_API.get().is_some(),
        alpha: backdrop.as_ref().map(|view| view.alphaValue()),
        material: backdrop.as_ref().map(|view| view.material()),
        blending_mode: backdrop.as_ref().map(|view| view.blendingMode()),
        state: backdrop.as_ref().map(|view| view.state()),
        reduce_transparency: NSWorkspace::sharedWorkspace()
            .accessibilityDisplayShouldReduceTransparency(),
    }
}
