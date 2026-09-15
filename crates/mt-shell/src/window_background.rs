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
    NSWindowDidEndSheetNotification, NSWindowDidResignKeyNotification, NSWindowOrderingMode,
    NSWindowWillBeginSheetNotification, NSWindowWillCloseNotification, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
#[cfg(debug_assertions)]
use objc2_app_kit::{NSDragOperation, NSImage};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString,
};

use crate::tab_controller::{RestoredTabRecord, TabController, TabRecord, TabStateSnapshot};
use crate::tabbar::{HeaderVisibilityPolicy, TabHeaderView, always_show_tabs_setting};
use crate::view::{TerminalView, guard};

pub struct Ivars {
    tabs: RefCell<Option<TabController>>,
    header: RefCell<Option<Retained<TabHeaderView>>>,
    backdrop: RefCell<Option<Retained<NSVisualEffectView>>>,
    requested: Cell<Option<SurfaceInputs>>,
    applied_radius: Cell<u32>,
    retry_pending: Cell<bool>,
    surface: Cell<Option<WindowSurface>>,
    shadow_suppressed: Cell<bool>,
    shadow_opacity: Cell<f64>,
    shadow_opaque: Cell<bool>,
    deferred_startup_closes: RefCell<Vec<crate::tab_model::TabId>>,
    always_show_tabs: Cell<bool>,
    force_show_single_tab: Cell<bool>,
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
    theme: mt_core::Theme,
}

/// Only compositor-owned values stay resident per window. `Theme` is larger and belongs to
/// the header's own equality cache, so broadcasts carry it transiently instead of retaining a
/// second copy in `WindowContentView`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SurfaceInputs {
    blur_radius: u32,
    opacity: f64,
    theme_bg: u32,
}

impl BackgroundInputs {
    fn surface(self) -> SurfaceInputs {
        SurfaceInputs {
            blur_radius: self.blur_radius,
            opacity: self.opacity,
            theme_bg: self.theme.bg,
        }
    }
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
        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            guard("terminal content setFrameSize:", || {
                let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
                // `NSWindow::setContentSize` is synchronous. Keep the selected pane's
                // renderer in that same transaction so input sent before the next run-loop
                // turn observes the new grid, including while a PTY is still being adopted.
                self.layout_children();
            });
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            guard("terminal content layout", || {
                let _: () = unsafe { msg_send![super(self), layout] };
                self.layout_children();
            });
        }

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
                if let Some(header) = self.ivars().header.borrow().as_ref() {
                    header.sync_accessibility_motion();
                }
            });
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &NSNotification) {
            guard("terminal window content close", || {
                if let Some(window) = self.window() {
                    crate::tabbar::cancel_native_tab_drag_from_window(&window);
                }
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

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _note: &NSNotification) {
            guard("terminal window resigned key", || {
                if let Some(header) = self.ivars().header.borrow().as_ref() {
                    header.cancel_pointer_interaction();
                }
            });
        }

        #[unsafe(method(windowSheetStateChanged:))]
        fn window_sheet_state_changed(&self, _note: &NSNotification) {
            guard("terminal window sheet state changed", || {
                // Close confirmation is application-modal by policy; rename and other
                // sheets are window-local. Re-evaluate every header on these rare edges
                // so its visual and AX state matches the exact creation preflight.
                crate::app::sync_new_tab_admission_for_all_windows();
                unsafe {
                    let _: () = msg_send![
                        self,
                        performSelector: sel!(refreshNewTabAdmission),
                        withObject: std::ptr::null::<objc2::runtime::AnyObject>(),
                        afterDelay: 0.0f64,
                    ];
                }
            });
        }

        #[unsafe(method(refreshNewTabAdmission))]
        fn refresh_new_tab_admission(&self) {
            guard("refresh New Tab admission", || {
                crate::app::sync_new_tab_admission_for_all_windows();
            });
        }

        #[unsafe(method(retryDeferredStartupTabClose))]
        fn retry_deferred_startup_tab_close(&self) {
            guard("retry deferred startup tab close", || {
                let id = {
                    let mut pending = self.ivars().deferred_startup_closes.borrow_mut();
                    (!pending.is_empty()).then(|| pending.remove(0))
                };
                let (Some(id), Some(window)) = (id, self.window()) else {
                    return;
                };
                crate::close::request_tab_id_after_startup_settle(&window, id);
            });
        }
    }
);

impl WindowContentView {
    fn remember_selected_focus(&self) {
        let focus = self
            .window()
            .and_then(|window| window.firstResponder())
            .and_then(|responder| responder.downcast::<TerminalView>().ok())
            .map(Retained::into_super);
        if let Some(tabs) = self.ivars().tabs.borrow_mut().as_mut() {
            tabs.remember_selected_focus(focus.as_deref());
        }
    }

    fn sync_public_window_title(&self) {
        let label = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .and_then(TabController::selected_label);
        if let (Some(window), Some(label)) = (self.window(), label) {
            window.setTitle(&objc2_foundation::NSString::from_str(&label));
        }
    }

    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        root: &NSView,
        initial_title: String,
    ) -> Retained<Self> {
        let tabs = TabController::new(mtm, frame, root, initial_title);
        Self::new_with_tabs(mtm, frame, tabs)
    }

    fn from_seeded_detached(
        mtm: MainThreadMarker,
        frame: NSRect,
        id: crate::tab_model::TabId,
    ) -> Retained<Self> {
        Self::new_with_tabs(
            mtm,
            frame,
            TabController::from_seeded_detached(mtm, frame, id),
        )
    }

    #[allow(dead_code)]
    fn from_detached_record(
        mtm: MainThreadMarker,
        frame: NSRect,
        record: TabRecord,
    ) -> Retained<Self> {
        Self::new_with_tabs(
            mtm,
            frame,
            TabController::from_seeded_detached_for_record(mtm, frame, record),
        )
    }

    fn new_with_tabs(mtm: MainThreadMarker, frame: NSRect, tabs: TabController) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            tabs: RefCell::new(None),
            header: RefCell::new(None),
            backdrop: RefCell::new(None),
            requested: Cell::new(None),
            applied_radius: Cell::new(0),
            retry_pending: Cell::new(false),
            surface: Cell::new(None),
            shadow_suppressed: Cell::new(false),
            shadow_opacity: Cell::new(1.0),
            shadow_opaque: Cell::new(true),
            deferred_startup_closes: RefCell::new(Vec::new()),
            always_show_tabs: Cell::new(always_show_tabs_setting()),
            force_show_single_tab: Cell::new(false),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setAutoresizesSubviews(false);
        let selected = tabs.selected_root().expect("selected tab root");
        let roots = tabs.roots();
        let theme = theme_below(&selected).unwrap_or_else(mt_core::default_theme);
        let header = TabHeaderView::new(mtm, NSRect::ZERO, &theme);
        for root in &roots {
            let hidden = !std::ptr::eq(&**root, &*selected);
            if hidden {
                prepare_terminals_for_custom_tab_attachment(root);
            }
            root.setHidden(hidden);
            this.addSubview(root);
        }
        this.addSubview(&header);
        *this.ivars().tabs.borrow_mut() = Some(tabs);
        *this.ivars().header.borrow_mut() = Some(header);
        this.layout_children();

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
            center.removeObserver_name_object(
                self.as_ref(),
                Some(NSWindowDidResignKeyNotification),
                None,
            );
            center.removeObserver_name_object(
                self.as_ref(),
                Some(NSWindowWillBeginSheetNotification),
                None,
            );
            center.removeObserver_name_object(
                self.as_ref(),
                Some(NSWindowDidEndSheetNotification),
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
                center.addObserver_selector_name_object(
                    self.as_ref(),
                    sel!(windowDidResignKey:),
                    Some(NSWindowDidResignKeyNotification),
                    Some(&window),
                );
                center.addObserver_selector_name_object(
                    self.as_ref(),
                    sel!(windowSheetStateChanged:),
                    Some(NSWindowWillBeginSheetNotification),
                    Some(&window),
                );
                center.addObserver_selector_name_object(
                    self.as_ref(),
                    sel!(windowSheetStateChanged:),
                    Some(NSWindowDidEndSheetNotification),
                    Some(&window),
                );
            }
        }
    }

    fn pane_root(&self) -> Option<Retained<NSView>> {
        self.ivars().tabs.borrow().as_ref()?.pane_root()
    }

    fn desired_header_height_for_count(&self, window: &NSWindow, tab_count: usize) -> f64 {
        HeaderVisibilityPolicy::new(
            tab_count,
            self.ivars().always_show_tabs.get(),
            self.ivars().force_show_single_tab.get(),
        )
        .desired_height(crate::settings_ui::zoom(), window.backingScaleFactor())
    }

    fn desired_header_height(&self, window: &NSWindow) -> f64 {
        let tab_count = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .map_or(0, TabController::len);
        self.desired_header_height_for_count(window, tab_count)
    }

    fn layout_children(&self) {
        let Some(wrapper) = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .and_then(TabController::selected_root)
        else {
            return;
        };
        let Some(root) = wrapper.pane_root() else {
            return;
        };
        let Some(header) = self.ivars().header.borrow().clone() else {
            fit(&root, self.bounds());
            return;
        };
        let header_height = self
            .window()
            .as_deref()
            .map_or(BAND_HEIGHT_FALLBACK, |window| {
                self.desired_header_height(window)
            });
        let (pane_frame, header_frame) = content_frames(self.bounds(), header_height);
        if wrapper.frame() != pane_frame {
            wrapper.setFrame(pane_frame);
        }
        // A hidden wrapper can already have the final outer frame while AppKit has
        // deferred layout of its pane tree. Selection must still publish the current
        // bounds before TerminalView restores a full-size drawable; otherwise the new
        // layer inherits stale/partial geometry and only the window background (with no
        // grid or Input Dock) is visible.
        wrapper.setNeedsLayout(true);
        wrapper.layoutSubtreeIfNeeded();
        if header.frame() != header_frame {
            header.setFrame(header_frame);
        }
        if let Some(theme) = theme_below(&root) {
            header.sync(&theme);
        }
        if let Some(window) = self.window()
            && let Some(tabs) = self.ivars().tabs.borrow().as_ref()
        {
            header.controller_changed(&window, tabs);
        }
    }

    /// Installs a new outer pane root while both old and new roots still belong to this
    /// window. The caller then moves the old root into the new split, or the survivor out
    /// of the old split, without any terminal seeing `window == nil`.
    fn stage_pane_root(&self, root: &NSView) {
        let staged = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .is_some_and(|tabs| tabs.stage_selected_pane_root(root));
        if staged {
            self.layout_children();
        }
    }

    fn stage_tab_pane_root(&self, id: crate::tab_model::TabId, root: &NSView) -> bool {
        let staged = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .is_some_and(|tabs| tabs.stage_pane_root(id, root));
        if staged
            && self
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .is_some_and(|tabs| tabs.is_selected(id))
        {
            self.layout_children();
        }
        staged
    }

    fn append_tab(&self, pane_root: &NSView, mtm: MainThreadMarker, initial_title: &str) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_restore::can_add_tab(&window, pane_root) {
            return false;
        }
        prepare_terminals_for_custom_tab_attachment(pane_root);
        self.remember_selected_focus();
        let next_tab_count = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .map_or(1, |tabs| tabs.len().saturating_add(1));
        let height = self
            .window()
            .as_deref()
            .map_or(BAND_HEIGHT_FALLBACK, |window| {
                self.desired_header_height_for_count(window, next_tab_count)
            });
        let pane_frame = content_frames(self.bounds(), height).0;
        let (_, transition) = {
            let mut tabs = self.ivars().tabs.borrow_mut();
            let Some(tabs) = tabs.as_mut() else {
                return false;
            };
            tabs.push_selected(mtm, pane_frame, pane_root, initial_title.to_owned())
        };
        crate::view::with_presentation_layer_transition(|| {
            if let Some(previous) = transition.previous {
                sync_terminals(&previous);
                previous.setHidden(true);
            }
            crate::view::flush_presentation_layer_suspension();
            transition.selected.setHidden(false);
            let header = self.ivars().header.borrow().clone();
            self.addSubview_positioned_relativeTo(
                &transition.selected,
                NSWindowOrderingMode::Below,
                header.as_deref().map(|view| &**view),
            );
            self.layout_children();
            activate_tab(&window, &transition.selected, transition.focus.as_deref());
        });
        self.sync_public_window_title();
        sync_new_tab_admission(&window);
        crate::app::invalidate_window_restoration(&window);
        true
    }

    fn select_tab(&self, index: usize) -> bool {
        let id = {
            let tabs = self.ivars().tabs.borrow();
            let Some(tabs) = tabs.as_ref() else {
                return false;
            };
            let Some(id) = tabs.id_at(index) else {
                return false;
            };
            id
        };
        self.select_tab_id(id)
    }

    fn select_tab_id(&self, id: crate::tab_model::TabId) -> bool {
        let already_selected = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .is_some_and(|tabs| tabs.is_selected(id));
        if already_selected {
            if let Some(header) = self.ivars().header.borrow().as_ref() {
                let _ = header.reveal_selected();
            }
            return true;
        }
        self.remember_selected_focus();
        let transition = {
            let mut tabs = self.ivars().tabs.borrow_mut();
            let Some(tabs) = tabs.as_mut() else {
                return false;
            };
            tabs.select_id(id)
        };
        let Some(transition) = transition else {
            return false;
        };
        crate::view::with_presentation_layer_transition(|| {
            if let Some(previous) = transition.previous {
                sync_terminals(&previous);
                previous.setHidden(true);
            }
            crate::view::flush_presentation_layer_suspension();
            transition.selected.setHidden(false);
            self.layout_children();
            self.sync_public_window_title();
            if let Some(window) = self.window() {
                activate_tab(&window, &transition.selected, transition.focus.as_deref());
                crate::app::invalidate_window_restoration(&window);
            }
        });
        true
    }

    fn reorder_tab(&self, source: usize, insertion: usize) -> bool {
        let changed = self
            .ivars()
            .tabs
            .borrow_mut()
            .as_mut()
            .is_some_and(|tabs| tabs.reorder_index(source, insertion));
        if changed {
            self.layout_children();
            if let Some(window) = self.window() {
                crate::app::invalidate_window_restoration(&window);
            }
        }
        changed
    }

    /// Extracts one live tab for another controller without running pane/session teardown.
    fn extract_tab(&self, index: usize, allow_last: bool) -> Option<TabRecord> {
        self.remember_selected_focus();
        let transition = {
            let mut tabs = self.ivars().tabs.borrow_mut();
            let tabs = tabs.as_mut()?;
            if tabs.len() <= 1 && !allow_last {
                return None;
            }
            let id = tabs.id_at(index)?;
            tabs.detach(id)?
        };

        if transition.selection_changed
            && let Some(selected) = transition.selected.as_ref()
        {
            selected.setHidden(false);
        }
        self.layout_children();
        if transition.selection_changed
            && let Some(selected) = transition.selected.as_ref()
        {
            if let Some(window) = self.window() {
                activate_tab(&window, selected, transition.focus.as_deref());
            }
            self.sync_public_window_title();
        }
        if let Some(window) = self.window()
            && let Some(header) = self.ivars().header.borrow().as_ref()
            && let Some(tabs) = self.ivars().tabs.borrow().as_ref()
        {
            header.controller_changed(&window, tabs);
        }

        // Moving the wrapper to the destination immediately fires the ordinary
        // viewDidMoveToWindow unregister/register pair. Removing it explicitly here keeps
        // the source hierarchy honest even if a later destination invariant fails.
        transition.record.root.removeFromSuperview();
        Some(transition.record)
    }

    /// Attaches one extracted live record and selects it. This is the sole destination
    /// path used by pointer and menu transfers, so both preserve identical focus/layer
    /// ordering and never start a replacement shell. Returns the record on failure so
    /// the caller can roll the source transaction back without losing the live tree.
    fn adopt_tab(&self, record: TabRecord, insertion: usize) -> Result<(), TabRecord> {
        self.adopt_tab_seeded(record, insertion, false)
    }

    /// Detach-window variant: replaces the seeded placeholder identity with the moved
    /// record instead of inserting a second order entry for the same stable ID.
    fn adopt_tab_seeded(
        &self,
        record: TabRecord,
        insertion: usize,
        seeded: bool,
    ) -> Result<(), TabRecord> {
        let Some(window) = self.window() else {
            return Err(record);
        };
        self.remember_selected_focus();
        let transition = {
            let mut tabs = self.ivars().tabs.borrow_mut();
            let Some(tabs) = tabs.as_mut() else {
                return Err(record);
            };
            if seeded {
                tabs.replace_seeded_selected(record)?
            } else {
                tabs.insert_detached_selected(insertion, record)?
            }
        };
        crate::view::with_presentation_layer_transition(|| {
            if let Some(previous) = transition.previous {
                sync_terminals(&previous);
                previous.setHidden(true);
            }
            crate::view::flush_presentation_layer_suspension();
            transition.selected.setHidden(false);
            let header = self.ivars().header.borrow().clone();
            self.addSubview_positioned_relativeTo(
                &transition.selected,
                NSWindowOrderingMode::Below,
                header.as_deref().map(|view| &**view),
            );
            self.layout_children();
            activate_tab(&window, &transition.selected, transition.focus.as_deref());
        });
        self.sync_public_window_title();
        sync_new_tab_admission(&window);
        crate::app::invalidate_window_restoration(&window);
        Ok(())
    }

    /// Reinserts an extracted record at its original source slot after a failed
    /// destination attach. The tab never belonged to the destination, so restoring it
    /// here is the whole rollback; a second failure leaves the record with the caller.
    fn reinsert_rolled_back(&self, record: TabRecord, insertion: usize) -> bool {
        self.adopt_tab(record, insertion).is_ok()
    }

    fn sync_from_settings(&self) {
        self.sync_from_settings_inner(false);
    }

    fn sync_from_settings_forced(&self) {
        self.sync_from_settings_inner(true);
    }

    fn sync_from_settings_inner(&self, force: bool) {
        self.sync_from_settings_inputs(background_inputs(), force);
    }

    fn sync_from_settings_inputs(&self, inputs: BackgroundInputs, force: bool) {
        // UI scale changes both the window-owned header frame and the header's retained
        // tab/control/Accessibility geometry. Invalidate the hierarchy before applying
        // compositor inputs so every existing window updates in this settings broadcast.
        self.ivars()
            .always_show_tabs
            .set(always_show_tabs_setting());
        self.setNeedsLayout(true);
        self.layoutSubtreeIfNeeded();
        self.sync_inputs(inputs, force);
    }

    fn sync_inputs(&self, inputs: BackgroundInputs, force: bool) {
        if self.window().is_none() {
            return;
        }
        // The header is AppKit-owned rather than part of any renderer. A settings
        // broadcast therefore has to push the resolved palette here explicitly; relying
        // on the next layout event left it stale until a tab or pointer interaction.
        if let Some(header) = self.ivars().header.borrow().as_ref() {
            header.sync(&inputs.theme);
        }
        let surface = inputs.surface();
        // Slider previews, full settings broadcasts and lifecycle callbacks can converge
        // on the same window request. Return before asking NSWorkspace or touching window
        // compositor state; a failed private transition deliberately bypasses the cache so
        // a later turn can retry it. Header sync has its own equality fast path above.
        if !force
            && !self.ivars().retry_pending.get()
            && self.ivars().requested.get() == Some(surface)
        {
            return;
        }
        self.ivars().requested.set(Some(surface));
        self.sync(surface.blur_radius, surface.opacity, surface.theme_bg);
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
            if let Some(root) = self
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .and_then(TabController::selected_root)
            {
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
        theme,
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

const BAND_HEIGHT_FALLBACK: f64 = mt_gpu::tab_layout::BAND_HEIGHT;

fn theme_below(view: &NSView) -> Option<mt_core::Theme> {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        return pane.pane_chrome().map(|chrome| chrome.theme);
    }
    view.subviews().iter().find_map(|child| theme_below(&child))
}

fn first_terminal(view: &NSView) -> Option<Retained<TerminalView>> {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        return Some(pane.retain());
    }
    view.subviews()
        .iter()
        .find_map(|child| first_terminal(&child))
}

/// Restores the pane the user last focused in this tab, falling back to the first live
/// terminal if that responder was removed while the tab was hidden.
fn restore_tab_focus(window: &NSWindow, root: &NSView, preferred: Option<&NSView>) {
    if let Some(preferred) = preferred
        && preferred
            .window()
            .is_some_and(|owner| std::ptr::eq(&*owner, window))
        && !preferred.isHiddenOrHasHiddenAncestor()
        && window.makeFirstResponder(Some(preferred))
    {
        return;
    }
    if let Some(pane) = first_terminal(root) {
        window.makeFirstResponder(Some(&pane));
    }
}

/// Completes a selection transaction in the only safe order for focus-reporting PTYs:
/// establish the real first responder first, then let every pane publish caret/focus state.
fn activate_tab(window: &NSWindow, root: &NSView, preferred: Option<&NSView>) {
    restore_tab_focus(window, root, preferred);
    sync_terminals(root);
}

fn sync_terminals(view: &NSView) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        pane.sync_custom_tab_visibility();
        return;
    }
    for child in view.subviews().iter() {
        sync_terminals(&child);
    }
}

fn prepare_terminals_for_custom_tab_attachment(view: &NSView) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        pane.prepare_for_custom_tab_attachment();
        return;
    }
    for child in view.subviews().iter() {
        prepare_terminals_for_custom_tab_attachment(&child);
    }
}

fn collect_terminals(view: &NSView, panes: &mut Vec<Retained<TerminalView>>) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        panes.push(pane.retain());
        return;
    }
    for child in view.subviews().iter() {
        collect_terminals(&child, panes);
    }
}

fn count_terminals(view: &NSView) -> usize {
    if view.downcast_ref::<TerminalView>().is_some() {
        return 1;
    }
    view.subviews()
        .iter()
        .map(|child| count_terminals(&child))
        .sum()
}

fn fit(view: &NSView, bounds: NSRect) {
    view.setFrame(NSRect::new(NSPoint::ZERO, bounds.size));
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
}

/// Splits the permanent content view into the terminal pane tree and one window-owned
/// header. Coordinates are AppKit's ordinary y-up points: the panes start at the bottom
/// and the header occupies the exact top band. Pure so split/header geometry can be
/// verified without constructing a window or a Metal layer.
fn content_frames(bounds: NSRect, header_height: f64) -> (NSRect, NSRect) {
    let height = if header_height.is_finite() {
        header_height.clamp(0.0, bounds.size.height.max(0.0))
    } else {
        0.0
    };
    let pane_height = (bounds.size.height - height).max(0.0);
    (
        NSRect::new(
            bounds.origin,
            NSSize::new(bounds.size.width.max(0.0), pane_height),
        ),
        NSRect::new(
            NSPoint::new(bounds.origin.x, bounds.origin.y + pane_height),
            NSSize::new(bounds.size.width.max(0.0), height),
        ),
    )
}

fn packed_colour(packed: u32) -> Retained<NSColor> {
    let [r, g, b, _] = packed.to_be_bytes();
    let channel = |value| f64::from(value) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(r), channel(g), channel(b), 1.0)
}

/// Gives a terminal window its permanent content container.
pub fn install(window: &NSWindow, root: &NSView, mtm: MainThreadMarker) {
    let frame = NSRect::new(NSPoint::ZERO, root.frame().size);
    let window_title = window.title().to_string();
    let initial_title = if window_title == crate::view::DEFAULT_TITLE {
        String::new()
    } else {
        window_title
    };
    let content = WindowContentView::new(mtm, frame, root, initial_title);
    window.setContentView(Some(&content));
    sync_new_tab_admission(window);
    keep_titlebar_controls_above_content(window);
    crate::app::startup_mark("window content installed");
}

/// Seeds a fresh terminal window with the moved tab's stable identity before the
/// source controller is touched. The placeholder owns no pane or process; the real
/// record replaces it inside [`transfer_tab`], so a failed transfer closes an empty
/// window without touching the live source session.
pub(crate) fn prepare_detached_window(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    mtm: MainThreadMarker,
) -> bool {
    let frame = NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size);
    let content = WindowContentView::from_seeded_detached(mtm, frame, id);
    window.setContentView(Some(&content));
    sync_new_tab_admission(window);
    keep_titlebar_controls_above_content(window);
    content.layout_children();
    true
}

/// Installs an already-live tab in a fresh terminal window. No TerminalView, renderer,
/// session, or PTY is created; ownership of the existing wrapper is transferred intact.
/// Kept for the restoration helper below; the detach path seeds the window first and
/// goes through [`transfer_tab`] instead.
#[allow(dead_code)]
pub(crate) fn install_detached(window: &NSWindow, record: TabRecord, mtm: MainThreadMarker) {
    let frame = NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size);
    let content = WindowContentView::from_detached_record(mtm, frame, record);
    window.setContentView(Some(&content));
    sync_new_tab_admission(window);
    keep_titlebar_controls_above_content(window);
    content.layout_children();
    if let Some(root) = content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .and_then(TabController::selected_root)
    {
        let focus = content
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .and_then(TabController::selected_focus);
        activate_tab(window, &root, focus.as_deref());
    }
}

pub(crate) struct RestoredTabInstall {
    pub(crate) root: Retained<NSView>,
    pub(crate) title: String,
    pub(crate) rename: Option<String>,
    pub(crate) focus: Option<Retained<NSView>>,
}

/// Installs every decoded custom tab into one window before AppKit reveals it.
pub(crate) fn install_restored_tabs(
    window: &NSWindow,
    tabs: Vec<RestoredTabInstall>,
    selected: usize,
    mtm: MainThreadMarker,
) -> Option<()> {
    let frame = NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size);
    let tab_count = tabs.len();
    let header_height = HeaderVisibilityPolicy::current(tab_count, false)
        .desired_height(crate::settings_ui::zoom(), window.backingScaleFactor());
    let pane_frame = content_frames(frame, header_height).0;
    let records = tabs
        .into_iter()
        .map(|tab| RestoredTabRecord {
            pane_root: tab.root,
            title: tab.title,
            rename: tab.rename,
            focus: tab.focus,
        })
        .collect();
    let controller = TabController::from_restored(mtm, pane_frame, records, selected)?;
    let content = WindowContentView::new_with_tabs(mtm, frame, controller);
    window.setContentView(Some(&content));
    sync_new_tab_admission(window);
    keep_titlebar_controls_above_content(window);
    content.layout_children();
    let root = content.ivars().tabs.borrow().as_ref()?.selected_root()?;
    let focus = content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .and_then(TabController::selected_focus);
    activate_tab(window, &root, focus.as_deref());
    Some(())
}

/// One startup-only pass after AppKit has applied the archived frame. Hidden tabs defer
/// ordinary live-resize layout, but restoration ratios need their final bounds once.
pub(crate) fn layout_all_tabs_for_restoration(window: &NSWindow) {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return;
    };
    let pane_frame = content_frames(content.bounds(), content.desired_header_height(window)).0;
    if let Some(tabs) = content.ivars().tabs.borrow().as_ref() {
        tabs.set_all_root_frames(pane_frame);
    }
}

#[must_use]
pub(crate) fn tab_state_snapshots(window: &NSWindow) -> Vec<TabStateSnapshot> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content.remember_selected_focus();
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .map(TabController::state_snapshots)
        })
        .unwrap_or_default()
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

/// Stages a replacement root in the exact tab containing `owner`, including when that tab
/// is hidden. This prevents background split teardown from touching the selected tab.
#[must_use]
pub(crate) fn stage_pane_root_for_view(owner: &NSView, root: &NSView) -> bool {
    let Some(id) = crate::tab_controller::tab_id_for_view(owner) else {
        return false;
    };
    owner
        .window()
        .is_some_and(|window| stage_pane_root_in_tab(&window, id, root))
}

#[must_use]
pub(crate) fn stage_pane_root_in_tab(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    root: &NSView,
) -> bool {
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.stage_tab_pane_root(id, root))
}

pub(crate) fn remember_tab_focus(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    focus: &NSView,
) -> bool {
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow_mut()
                .as_mut()
                .map(|tabs| tabs.remember_focus(id, focus))
        })
        .unwrap_or(false)
}

/// Adds and selects one custom tab inside an existing terminal window.
#[must_use]
#[doc(hidden)]
pub fn append_tab(
    window: &NSWindow,
    root: &NSView,
    mtm: MainThreadMarker,
    initial_title: &str,
) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.append_tab(root, mtm, initial_title))
}

/// Selects a custom tab by its current visible order.
#[must_use]
#[doc(hidden)]
pub fn select_tab(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.select_tab(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn transfer_tab_id_for_probe(
    source: &NSWindow,
    source_index: usize,
    destination: &NSWindow,
    insertion: usize,
) -> bool {
    let Some(id) = tab_id_at(source, source_index) else {
        return false;
    };
    transfer_tab(source, id, destination, insertion)
}

/// Opens the window-scoped, lazily constructed native list of every custom tab.
/// Also the keyboard path for moves: each row carries the same Move submenu as the
/// pointer context menu, so no visible chevron or drag is required.
#[must_use]
pub(crate) fn show_all_tabs(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.show_all_tabs())
}

/// The one meaningful local-tab-bar action for a window. A tab strip that is required by
/// multiple tabs or the global setting must not accept a click that only changes what a
/// later, single-tab window will look like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SingleTabVisibilityMenuState {
    Show,
    Hide,
    Required,
}

impl SingleTabVisibilityMenuState {
    #[cfg(test)]
    fn for_window(tab_count: usize, always_show_tabs: bool, force_show_tabs: bool) -> Self {
        Self::for_policy(HeaderVisibilityPolicy::new(
            tab_count,
            always_show_tabs,
            force_show_tabs,
        ))
    }

    fn for_policy(policy: HeaderVisibilityPolicy) -> Self {
        if policy.tab_bar_required() {
            Self::Required
        } else if policy.tabs_visible() {
            Self::Hide
        } else {
            Self::Show
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Show => "Show Tab Bar",
            Self::Hide | Self::Required => "Hide Tab Bar",
        }
    }
}

/// Returns the contextual local-tab-bar action for this window. It reads only the window's
/// controller and the shared setting; no tab roots are walked during menu validation.
#[must_use]
pub(crate) fn single_tab_visibility_menu_state(
    window: &NSWindow,
) -> Option<SingleTabVisibilityMenuState> {
    let content = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())?;
    let tab_count = content.ivars().tabs.borrow().as_ref()?.len();
    let policy = HeaderVisibilityPolicy::new(
        tab_count,
        content.ivars().always_show_tabs.get(),
        content.ivars().force_show_single_tab.get(),
    );
    Some(SingleTabVisibilityMenuState::for_policy(policy))
}

/// Updates Window ▸ Tab Bar's contextual label and enabled state. This runs only during
/// AppKit menu validation, so creating the short NSString does not touch rendering or pointer
/// paths.
pub(crate) fn validate_single_tab_visibility_menu_item(
    window: &NSWindow,
    item: &objc2_app_kit::NSMenuItem,
) -> bool {
    let Some(state) = single_tab_visibility_menu_state(window) else {
        return false;
    };
    item.setTitle(&NSString::from_str(state.title()));
    state != SingleTabVisibilityMenuState::Required
}

/// Toggles the per-window single-tab strip without touching the global `Always show tabs`
/// setting. Returns false when a required tab bar must stay visible or the window is stale.
pub(crate) fn toggle_single_tab_visibility(window: &NSWindow) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let Some(state) = single_tab_visibility_menu_state(window) else {
        return false;
    };
    let enabled = match state {
        SingleTabVisibilityMenuState::Show => true,
        SingleTabVisibilityMenuState::Hide => false,
        SingleTabVisibilityMenuState::Required => return false,
    };
    content.ivars().force_show_single_tab.set(enabled);
    {
        let tabs = content.ivars().tabs.borrow();
        if let (Some(header), Some(tabs)) = (content.ivars().header.borrow().clone(), tabs.as_ref())
        {
            header.set_force_show_tabs(enabled);
            header.controller_changed_forced(window, tabs);
        }
    }
    content.layout_children();
    true
}

#[doc(hidden)]
pub fn toggle_single_tab_visibility_for_probe(window: &NSWindow) -> bool {
    toggle_single_tab_visibility(window)
}

/// Selects the exact stable identity captured by an overflow menu or asynchronous UI.
#[must_use]
pub(crate) fn select_tab_id(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.select_tab_id(id))
}

#[must_use]
pub(crate) fn reorder_tab(window: &NSWindow, source: usize, insertion: usize) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .is_some_and(|content| content.reorder_tab(source, insertion))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn reorder_tab_for_probe(window: &NSWindow, source: usize, insertion: usize) -> bool {
    reorder_tab(window, source, insertion)
}

/// Moves one live tab between two terminal windows in the same process.
///
/// The transaction is atomic from the caller's view: the source keeps its exact record
/// when the destination rejects it, and an already-extracted record is reinserted at
/// its original source slot before failure is reported. The moved tab keeps its stable
/// ID, pane tree, renderer/layer identity and focus; no shell is recreated and no close
/// confirmation is presented for the preserved session. An emptied source window closes
/// only after the destination has attached and activated the tab.
#[must_use]
pub(crate) fn transfer_tab(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
    insertion: usize,
) -> bool {
    transfer_tab_into(source, id, destination, insertion, false)
}

/// Detach variant of [`transfer_tab`]: the destination controller was seeded with the
/// moved stable ID before the source is touched, so the extracted record lands on an
/// already-reserved identity instead of allocating a duplicate order entry.
#[must_use]
pub(crate) fn transfer_tab_into_seeded(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
) -> bool {
    transfer_tab_into(source, id, destination, 0, true)
}

struct TransferPreflight {
    source_content: Retained<WindowContentView>,
    destination_content: Retained<WindowContentView>,
    source_index: usize,
}

/// Checks the exact non-seeded transfer transaction without mutating either window.
/// Menu target discovery uses this same preflight as the eventual action, so a full
/// destination is not offered as a move target that can only fail when selected.
#[must_use]
pub(crate) fn can_transfer_tab(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
) -> bool {
    transfer_tab_preflight(source, id, destination, false).is_some()
}

fn transfer_tab_preflight(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
    seeded_destination: bool,
) -> Option<TransferPreflight> {
    if std::ptr::eq(source, destination)
        || crate::close::confirmation_pending()
        || !crate::app::live_terminal_window(source)
        || (!seeded_destination && !crate::app::live_terminal_window(destination))
        || source.attachedSheet().is_some()
        || destination.attachedSheet().is_some()
    {
        return None;
    }
    let source_content = source.contentView()?.downcast::<WindowContentView>().ok()?;
    let destination_content = destination
        .contentView()?
        .downcast::<WindowContentView>()
        .ok()?;
    let (source_index, moved_root) = {
        let source_tabs = source_content.ivars().tabs.borrow();
        let source_tabs = source_tabs.as_ref()?;
        let source_index = source_tabs
            .ids()
            .iter()
            .position(|candidate| *candidate == id)?;
        let moved_root = source_tabs.root(id)?.pane_root()?;
        (source_index, moved_root)
    };
    let destination_identity_valid = {
        let destination_tabs = destination_content.ivars().tabs.borrow();
        let Some(destination_tabs) = destination_tabs.as_ref() else {
            return None;
        };
        if seeded_destination {
            destination_tabs.ids().contains(&id)
        } else {
            let source_tabs = source_content.ivars().tabs.borrow();
            source_tabs.as_ref().is_some_and(|source_tabs| {
                crate::tab_model::TabOrder::can_transfer(
                    source_tabs.ids(),
                    destination_tabs.ids(),
                    false,
                    id,
                )
            })
        }
    };
    if !destination_identity_valid
        || !crate::window_restore::can_admit_live_tab(destination, &moved_root, seeded_destination)
    {
        return None;
    }
    Some(TransferPreflight {
        source_content,
        destination_content,
        source_index,
    })
}

fn transfer_tab_into(
    source: &NSWindow,
    id: crate::tab_model::TabId,
    destination: &NSWindow,
    insertion: usize,
    seeded_destination: bool,
) -> bool {
    let Some(preflight) = transfer_tab_preflight(source, id, destination, seeded_destination)
    else {
        return false;
    };
    let TransferPreflight {
        source_content,
        destination_content,
        source_index,
    } = preflight;
    let Some(record) = source_content.extract_tab(source_index, true) else {
        return false;
    };
    let destination_len = destination_content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .map_or(0, TabController::len);
    let insertion = if seeded_destination {
        0
    } else {
        crate::tab_model::TabOrder::clamp_insertion(insertion, destination_len)
    };
    if let Err(record) = destination_content.adopt_tab_seeded(record, insertion, seeded_destination)
    {
        // The tab was already detached from the source view hierarchy. Restore it at
        // its original slot so a cancelled transfer never loses a live session.
        let _ = source_content.reinsert_rolled_back(record, source_index);
        return false;
    }
    // `activate_tab` installs the destination pane as first responder, but it cannot
    // make a background or miniaturized NSWindow visible. Complete the user-visible move
    // before an emptied source is allowed to close so keyboard focus never falls through
    // to an unrelated window while the transferred live session remains hidden.
    if destination.isMiniaturized() {
        destination.deminiaturize(None);
    }
    destination.makeKeyAndOrderFront(None);
    // Extraction already removed the record from the source hierarchy. Reaching here
    // means the destination owns and shows it, so only an emptied source may close —
    // and only without the destructive-close sheet, since no session was terminated.
    sync_new_tab_admission(source);
    crate::app::invalidate_window_restoration(source);
    let source_empty = source_content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .is_none_or(|tabs| tabs.len() == 0);
    if source_empty {
        crate::app::release_window(source.windowNumber());
        source.close();
        crate::app::invalidate_window_restoration(destination);
        return true;
    }
    crate::app::invalidate_window_restoration(destination);
    true
}

#[must_use]
pub(crate) fn select_last_tab(window: &NSWindow) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let Some(last) = content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .and_then(|tabs| tabs.len().checked_sub(1))
    else {
        return false;
    };
    content.select_tab(last)
}

#[must_use]
pub(crate) fn tab_pane_root(view: &NSView) -> Option<Retained<NSView>> {
    let mut cursor = Some(view.retain());
    while let Some(candidate) = cursor {
        if let Some(root) = candidate.downcast_ref::<crate::tab_controller::TabRootView>() {
            return root.pane_root();
        }
        cursor = unsafe { candidate.superview() };
    }
    None
}

/// Returns the stable identity of the custom tab containing `view`.
#[must_use]
pub(crate) fn tab_id_for_view(view: &NSView) -> Option<crate::tab_model::TabId> {
    crate::tab_controller::tab_id_for_view(view)
}

/// The custom-tab facts one 20 Hz model-pump iteration needs. Resolving them together is
/// load-bearing for many-tab idle CPU: split ancestry and controller ownership are walked
/// once, not once each for caret, pane count, identity and title ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TabPumpContext {
    pub(crate) selected: bool,
    pub(crate) pane_count: usize,
    pub(crate) owns_title: bool,
}

/// Hidden panes never own the caret, so counting every terminal in their split tree would
/// be pure overhead. Keep this decision as a tiny pure helper so the 20 Hz hot-path invariant
/// has a regression test without requiring AppKit instrumentation.
#[inline]
fn pane_count_for_model_pump(selected: bool, count_selected: impl FnOnce() -> usize) -> usize {
    if selected { count_selected().max(1) } else { 1 }
}

/// Resolves custom-tab membership and title ownership in one bounded ancestry walk.
///
/// The selected tab follows the real first responder exactly. Hidden tabs have no window
/// first responder of their own, so their last remembered pane remains the title owner and
/// may continue publishing OSC/CWD changes into that tab's retained label. This restores
/// the useful native-tab behaviour without letting a background tab overwrite the public
/// title of the shared `NSWindow`.
#[must_use]
pub(crate) fn tab_pump_context(view: &NSView) -> Option<TabPumpContext> {
    let root = crate::tab_controller::tab_root_for_view(view)?;
    let id = root.id();
    let window = view.window()?;
    let content = window.contentView()?.downcast::<WindowContentView>().ok()?;
    let (selected, hidden_owns_title) = {
        let tabs = content.ivars().tabs.borrow();
        let tabs = tabs.as_ref()?;
        let selected = tabs.is_selected(id);
        (selected, !selected && tabs.focus_is(id, view))
    };
    let pane_count = pane_count_for_model_pump(selected, || {
        root.pane_root()
            .as_deref()
            .map(count_terminals)
            .unwrap_or(1)
    });
    let owns_title = if selected {
        window.firstResponder().is_some_and(|responder| {
            responder
                .downcast_ref::<TerminalView>()
                .is_some_and(|pane| {
                    let pane: &NSView = pane;
                    std::ptr::eq(pane, view)
                })
        })
    } else {
        hidden_owns_title
    };
    Some(TabPumpContext {
        selected,
        pane_count,
        owns_title,
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn request_surface_close_for_probe(view: &TerminalView) {
    crate::close::request_surface(view);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn request_other_tabs_close_for_probe(window: &NSWindow) {
    crate::close::request_other_tabs(window);
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn request_tab_close_for_probe(window: &NSWindow, index: usize) {
    crate::close::request_tab_at(window, index);
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn close_tab_for_probe(window: &NSWindow, index: usize) -> bool {
    tab_id_at(window, index).is_some_and(|id| close_tab(window, id))
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_drag_point_for_probe(window: &NSWindow, index: usize) -> Option<NSPoint> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .and_then(|header| header.tab_center_in_window_for_probe(index))
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_drag_snapshot_for_probe(window: &NSWindow) -> Option<(usize, usize, bool)> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .and_then(|header| header.drag_snapshot_for_probe())
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_header_view_for_probe(window: &NSWindow) -> Option<Retained<NSView>> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .map(Retained::into_super)
}

/// Exercises the same retained preview transition used by native drag enter/exit without
/// synthesizing an `NSDraggingInfo`. Geometry tests use it to pin the compact-host invariant;
/// physical pasteboard delivery remains covered by the real AppKit drag path.
#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_external_drop_preview_for_probe(window: &NSWindow, visible: bool) -> bool {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .is_some_and(|header| header.set_external_drop_preview_for_probe(visible))
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn native_tab_drag_preview_for_probe(
    window: &NSWindow,
    index: usize,
) -> Option<(Retained<NSImage>, NSRect)> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .and_then(|header| header.native_drag_preview_for_probe(index))
}

#[must_use]
pub(crate) fn select_tab_relative(window: &NSWindow, delta: isize) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    content.remember_selected_focus();
    let transition = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        let Some(tabs) = tabs.as_mut() else {
            return false;
        };
        tabs.select_relative(delta)
    };
    let Some(transition) = transition else {
        return false;
    };
    crate::view::with_presentation_layer_transition(|| {
        if let Some(previous) = transition.previous {
            sync_terminals(&previous);
            previous.setHidden(true);
        }
        crate::view::flush_presentation_layer_suspension();
        transition.selected.setHidden(false);
        content.layout_children();
        content.sync_public_window_title();
        activate_tab(window, &transition.selected, transition.focus.as_deref());
        crate::app::invalidate_window_restoration(window);
    });
    true
}

/// Gives an untouched integrated shell one bounded chance to finish transient startup
/// helpers before close risk is sampled. The stable TabId survives selection changes;
/// duplicate Cmd-W delivery coalesces instead of queueing duplicate close decisions.
pub(crate) fn defer_startup_tab_close(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    {
        let mut pending = content.ivars().deferred_startup_closes.borrow_mut();
        if pending.contains(&id) {
            return true;
        }
        pending.push(id);
    }
    unsafe {
        let _: () = msg_send![
            &*content,
            performSelector: sel!(retryDeferredStartupTabClose),
            withObject: std::ptr::null::<objc2::runtime::AnyObject>(),
            afterDelay: 0.25f64,
        ];
    }
    true
}

/// Updates the per-tab shell title. Returns true when the view belongs to a custom tab;
/// the custom path also owns the public NSWindow title and applies a pinned rename there.
#[must_use]
pub(crate) fn update_tab_title(view: &NSView, title: &str) -> bool {
    let Some(id) = crate::tab_controller::tab_id_for_view(view) else {
        return false;
    };
    let Some(window) = view.window() else {
        return false;
    };
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let (stored_changed, label_changed, selected) = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        let Some(tabs) = tabs.as_mut() else {
            return false;
        };
        let (stored_changed, label_changed) = tabs.set_title(id, title);
        (stored_changed, label_changed, tabs.is_selected(id))
    };
    if label_changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(&window, tabs);
    }
    // A pinned rename already owns the public title. Underlying OSC title churn must
    // still be retained for later rename removal/restoration, but must not repeatedly
    // allocate an NSString and reassign the unchanged NSWindow title.
    if selected && label_changed {
        content.sync_public_window_title();
    }
    if stored_changed {
        crate::app::invalidate_window_restoration(&window);
    }
    true
}

#[must_use]
pub(crate) fn tab_label(window: &NSWindow, id: crate::tab_model::TabId) -> Option<String> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.label(id))
}

pub(crate) fn rename_selected_tab(window: &NSWindow, name: Option<&str>) -> bool {
    let Some(id) = selected_tab_id(window) else {
        return false;
    };
    rename_tab(window, id, name)
}

pub(crate) fn rename_tab(
    window: &NSWindow,
    id: crate::tab_model::TabId,
    name: Option<&str>,
) -> bool {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return false;
    };
    let changed = content
        .ivars()
        .tabs
        .borrow_mut()
        .as_mut()
        .is_some_and(|tabs| tabs.rename(id, name));
    if changed
        && let Some(header) = content.ivars().header.borrow().as_ref()
        && let Some(tabs) = content.ivars().tabs.borrow().as_ref()
    {
        header.controller_changed(window, tabs);
    }
    if changed && selected_tab_id(window) == Some(id) {
        content.sync_public_window_title();
    }
    if changed {
        crate::app::invalidate_window_restoration(window);
    }
    changed
}

#[must_use]
pub(crate) fn tab_content_rect(window: &NSWindow) -> Option<NSRect> {
    let content = window.contentView()?.downcast::<WindowContentView>().ok()?;
    Some(NSRect::new(
        NSPoint::ZERO,
        content
            .ivars()
            .tabs
            .borrow()
            .as_ref()?
            .selected_root()?
            .bounds()
            .size,
    ))
}

#[must_use]
#[doc(hidden)]
pub fn tab_count(window: &NSWindow) -> usize {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .map(TabController::len)
        })
        .unwrap_or(0)
}

/// Refreshes the header's cached New Tab state after a tab/pane/sheet boundary.
/// Capacity walks remain on these discrete mutations and never enter draw or mouse-move.
pub(crate) fn sync_new_tab_admission(window: &NSWindow) {
    crate::tabbar::advance_new_tab_admission_revision();
    let enabled = !crate::close::confirmation_pending()
        && window.attachedSheet().is_none()
        && crate::window_restore::can_add_single_pane_tab(window);
    if let Some(header) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
    {
        header.set_new_tab_enabled(enabled);
    }
}

#[must_use]
pub(crate) fn selected_tab_id(window: &NSWindow) -> Option<crate::tab_model::TabId> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.selected_id())
}

#[must_use]
pub(crate) fn tab_id_at(window: &NSWindow, index: usize) -> Option<crate::tab_model::TabId> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.id_at(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_deep_link_for_probe(window: &NSWindow, index: usize) -> Option<String> {
    tab_id_at(window, index).map(crate::tab_model::TabId::deep_link)
}

#[must_use]
pub(crate) fn tab_ids(window: &NSWindow) -> Vec<crate::tab_model::TabId> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .map(|tabs| tabs.ids().to_vec())
        })
        .unwrap_or_default()
}

/// Borrowed stable-ID membership for drag validation. Unlike `tab_ids`, this does not
/// copy the complete order on every native dragging update.
#[must_use]
pub(crate) fn contains_tab_id(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    tab_index(window, id).is_some()
}

/// Borrowed current index for one stable identity.
#[must_use]
pub(crate) fn tab_index(window: &NSWindow, id: crate::tab_model::TabId) -> Option<usize> {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            content
                .ivars()
                .tabs
                .borrow()
                .as_ref()
                .and_then(|tabs| tabs.ids().iter().position(|candidate| *candidate == id))
        })
}

#[must_use]
pub(crate) fn tab_pane_count(window: &NSWindow) -> usize {
    window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            let tabs = content.ivars().tabs.borrow();
            let tabs = tabs.as_ref()?;
            Some(
                tabs.ids()
                    .iter()
                    .filter_map(|id| tabs.root(*id))
                    .map(|root| count_terminals(&root))
                    .sum(),
            )
        })
        .unwrap_or(0)
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_pane_count_for_probe(window: &NSWindow) -> usize {
    tab_pane_count(window)
}

#[must_use]
pub(crate) fn tab_panes(
    window: &NSWindow,
    id: crate::tab_model::TabId,
) -> Vec<Retained<TerminalView>> {
    let Some(root) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.root(id))
    else {
        return Vec::new();
    };
    let mut panes = Vec::new();
    collect_terminals(&root, &mut panes);
    panes
}

/// Removes the selected custom tab after close policy has authorized the transaction.
/// Returns false for the last tab: its caller must use the ordinary window-close path.
#[must_use]
#[doc(hidden)]
pub fn close_selected_tab(window: &NSWindow) -> bool {
    let Some(id) = selected_tab_id(window) else {
        return false;
    };
    close_tab(window, id)
}

/// Removes one exact stable tab after close policy has authorized the transaction.
#[must_use]
pub(crate) fn close_tab(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    close_tabs(window, &[id]) == 1
}

/// Completes a close that was already authorized for one stable tab identity.
///
/// A confirmation sheet may stay open while another tab exits. The captured target must
/// still close if it became the sole survivor, but an already-vanished target must never
/// cause the remaining tab or window to close.
pub(crate) fn close_authorized_tab(window: &NSWindow, id: crate::tab_model::TabId) -> bool {
    let count = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
        .and_then(|content| {
            let tabs = content.ivars().tabs.borrow();
            let tabs = tabs.as_ref()?;
            tabs.ids().contains(&id).then_some(tabs.len())
        });
    match count {
        None => false,
        Some(1) => {
            window.close();
            true
        }
        Some(_) => close_tab(window, id),
    }
}

/// Completes one already-authorized batch against the identities that still exist.
///
/// If every current tab belongs to the captured batch, the authorization now covers the
/// whole window and must close it. Tabs created after the sheet opened are absent from the
/// captured set and therefore always survive.
pub(crate) fn close_authorized_tabs(window: &NSWindow, ids: &[crate::tab_model::TabId]) -> usize {
    let current = tab_ids(window);
    let live: Vec<_> = ids
        .iter()
        .copied()
        .filter(|id| current.contains(id))
        .collect();
    if live.is_empty() {
        return 0;
    }
    if live.len() == current.len() {
        let count = live.len();
        window.close();
        return count;
    }
    close_tabs(window, &live)
}

/// Removes several exact tabs as one visual and lifecycle transaction. This is used by
/// “Close Other Tabs” so survivors slide once, focus changes at most once, and the header
/// never exposes intermediate orders.
#[must_use]
pub(crate) fn close_tabs(window: &NSWindow, ids: &[crate::tab_model::TabId]) -> usize {
    let Some(content) = window
        .contentView()
        .and_then(|view| view.downcast::<WindowContentView>().ok())
    else {
        return 0;
    };
    if content
        .ivars()
        .tabs
        .borrow()
        .as_ref()
        .is_none_or(|tabs| tabs.len() <= 1)
    {
        return 0;
    }
    content.remember_selected_focus();
    let (removed, selected, focus, selection_changed) = {
        let mut tabs = content.ivars().tabs.borrow_mut();
        let Some(tabs) = tabs.as_mut() else {
            return 0;
        };
        let previous = tabs.selected_id();
        let mut removed = Vec::with_capacity(ids.len().min(tabs.len().saturating_sub(1)));
        for id in ids.iter().copied() {
            if tabs.len() <= 1 {
                break;
            }
            if let Some(transition) = tabs.remove(id) {
                removed.push(transition.removed);
            }
        }
        let selection_changed = previous != tabs.selected_id();
        (
            removed,
            tabs.selected_root(),
            tabs.selected_focus(),
            selection_changed,
        )
    };
    if removed.is_empty() {
        return 0;
    }
    crate::view::with_presentation_layer_transition(|| {
        for root in &removed {
            // Make a closing selected tab unselected before releasing its drawable.
            sync_terminals(root);
            let mut closing = Vec::new();
            collect_terminals(root, &mut closing);
            for pane in &closing {
                pane.teardown_custom_tab();
            }
            root.removeFromSuperview();
        }
        crate::view::flush_presentation_layer_suspension();
        if let Some(selected) = selected {
            selected.setHidden(false);
            content.layout_children();
            if selection_changed {
                restore_tab_focus(window, &selected, focus.as_deref());
                content.sync_public_window_title();
            }
            sync_terminals(&selected);
        }
    });
    let removed_count = removed.len();
    sync_new_tab_admission(window);
    crate::app::invalidate_window_restoration(window);
    removed_count
}

#[must_use]
pub(crate) fn is_selected_tab_view(view: &NSView) -> bool {
    let Some(id) = crate::tab_controller::tab_id_for_view(view) else {
        return true;
    };
    let Some(window) = view.window() else {
        return false;
    };
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().tabs.borrow().as_ref()?.selected_id())
        == Some(id)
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
        content.sync_from_settings_inputs(inputs, false);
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

/// Read-only custom-header state for AppKit integration tests and Agent diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabHeaderSnapshot {
    pub installed: bool,
    pub theme_key: Option<&'static str>,
    pub palette_bg: Option<u32>,
    pub palette_fg: Option<u32>,
    pub palette_accent: Option<u32>,
    pub count: usize,
    pub labels: Vec<String>,
    pub selected: Option<usize>,
    pub native_bar_visible: bool,
    pub automatic_window_drag: bool,
    pub motion_active: bool,
    pub moving_tabs: usize,
    pub appearing_tabs: usize,
    pub plus_moving: bool,
    pub overflow: bool,
    pub scroll_offset_milli: i64,
    pub max_scroll_milli: i64,
    pub viewport_anchor: Option<(usize, i64)>,
    pub tab_widths_milli: Vec<i64>,
    pub band_height_milli: i64,
    pub tab_height_milli: i64,
    pub plus_rect_milli: (i64, i64, i64, i64),
    pub overview_rect_milli: (i64, i64, i64, i64),
    pub title_measurements: u64,
    pub title_run_builds: u64,
    pub draw_calls: u64,
}

#[must_use]
pub fn tab_header_snapshot(window: &NSWindow) -> TabHeaderSnapshot {
    let header = window.contentView().and_then(|content| {
        content
            .subviews()
            .iter()
            .find_map(|view| view.downcast::<TabHeaderView>().ok())
    });
    let snapshot = header.as_ref().map(|header| header.snapshot());
    TabHeaderSnapshot {
        installed: header.is_some(),
        theme_key: snapshot.as_ref().map(|snapshot| snapshot.theme_key),
        palette_bg: snapshot.as_ref().map(|snapshot| snapshot.palette_bg),
        palette_fg: snapshot.as_ref().map(|snapshot| snapshot.palette_fg),
        palette_accent: snapshot.as_ref().map(|snapshot| snapshot.palette_accent),
        count: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.labels.len()),
        labels: snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| snapshot.labels.clone()),
        selected: snapshot.as_ref().and_then(|snapshot| snapshot.selected),
        native_bar_visible: crate::tabbar::native_strip_visible(window),
        automatic_window_drag: header
            .as_ref()
            .is_some_and(|header| header.mouseDownCanMoveWindow()),
        motion_active: snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.motion_active),
        moving_tabs: snapshot.as_ref().map_or(0, |snapshot| snapshot.moving_tabs),
        appearing_tabs: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.appearing_tabs),
        plus_moving: snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.plus_moving),
        overflow: snapshot.as_ref().is_some_and(|snapshot| snapshot.overflow),
        scroll_offset_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.scroll_offset_milli),
        max_scroll_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.max_scroll_milli),
        viewport_anchor: snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.viewport_anchor),
        tab_widths_milli: snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| snapshot.tab_widths_milli.clone()),
        band_height_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.band_height_milli),
        tab_height_milli: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.tab_height_milli),
        plus_rect_milli: snapshot
            .as_ref()
            .map_or((0, 0, 0, 0), |snapshot| snapshot.plus_rect_milli),
        overview_rect_milli: snapshot
            .as_ref()
            .map_or((0, 0, 0, 0), |snapshot| snapshot.overview_rect_milli),
        title_measurements: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.title_measurements),
        title_run_builds: snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.title_run_builds),
        draw_calls: snapshot.as_ref().map_or(0, |snapshot| snapshot.draw_calls),
    }
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn force_full_tab_metric_rebuild_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.force_full_metric_rebuild_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_accessibility_tab_action_for_probe(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.perform_accessibility_tab_action_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn accessibility_tab_controls_for_probe(window: &NSWindow) -> Vec<(isize, bool, bool)> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(Vec::new, |header| header.accessibility_controls_for_probe())
}

#[must_use]
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn new_tab_admission_for_probe(window: &NSWindow) -> Option<(bool, Option<bool>)> {
    window
        .contentView()
        .and_then(|content| content.downcast::<WindowContentView>().ok())
        .and_then(|content| content.ivars().header.borrow().clone())
        .map(|header| header.new_tab_admission_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn accessibility_tab_frames_for_probe(
    window: &NSWindow,
) -> Vec<(isize, bool, (i64, i64, i64, i64))> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(Vec::new, |header| header.accessibility_frames_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn tab_presentation_geometry_for_probe(
    window: &NSWindow,
) -> (
    Vec<(i64, i64, i64, i64)>,
    (i64, i64, i64, i64),
    (i64, i64, i64, i64),
    (i64, i64, i64, i64),
) {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(
            || (Vec::new(), (0, 0, 0, 0), (0, 0, 0, 0), (0, 0, 0, 0)),
            |header| header.presentation_geometry_for_probe(),
        )
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn begin_pointer_close_series_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.begin_pointer_close_series_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn finish_pointer_close_series_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.finish_pointer_close_series_for_probe();
            true
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn arm_native_tab_drag_for_probe(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.arm_native_drag_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn finish_native_tab_drag_for_probe(window: &NSWindow) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.finish_native_drag_for_probe();
            true
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn finish_native_tab_drag_at_for_probe(
    window: &NSWindow,
    screen_point: NSPoint,
    operation: NSDragOperation,
    completed: bool,
    destination_attempted: bool,
    hovered_destination: Option<isize>,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.finish_native_drag_at_for_probe(
                screen_point,
                operation,
                completed,
                destination_attempted,
                hovered_destination,
            )
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn scroll_tabs_for_probe(window: &NSWindow, offset: f64) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.scroll_to_for_probe(offset))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn set_tab_title_for_probe(window: &NSWindow, index: usize, title: &str) -> bool {
    let Some(id) = tab_id_at(window, index) else {
        return false;
    };
    let Some(pane) = tab_panes(window, id).into_iter().next() else {
        return false;
    };
    update_tab_title(&pane, title)
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_all_tabs_menu_item_for_probe(window: &NSWindow, index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.perform_all_tabs_menu_item_for_probe(index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn all_tabs_menu_rows_for_probe(window: &NSWindow) -> Vec<(String, bool)> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .map_or_else(Vec::new, |header| header.all_tabs_menu_rows_for_probe())
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_stale_all_tabs_menu_item_for_probe(
    window: &NSWindow,
    item_index: usize,
    close_index: usize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.perform_stale_all_tabs_menu_item_for_probe(item_index, close_index)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_context_close_after_selection_for_probe(
    window: &NSWindow,
    target_index: usize,
    selected_index: usize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.perform_context_close_after_selection_for_probe(target_index, selected_index)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_context_move_after_selection_for_probe(
    window: &NSWindow,
    target_index: usize,
    selected_index: usize,
    destination_number: isize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header.perform_context_move_after_selection_for_probe(
                target_index,
                selected_index,
                destination_number,
            )
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_stale_context_close_for_probe(window: &NSWindow, target_index: usize) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| header.perform_stale_context_close_for_probe(target_index))
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn perform_context_close_others_after_selection_for_probe(
    window: &NSWindow,
    keep_index: usize,
    selected_index: usize,
) -> bool {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .is_some_and(|header| {
            header
                .perform_context_close_others_after_selection_for_probe(keep_index, selected_index)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn context_close_others_enabled_for_probe(
    window: &NSWindow,
    target_index: usize,
    close_before_validation: Option<usize>,
) -> Option<bool> {
    window
        .contentView()
        .and_then(|content| {
            content
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<TabHeaderView>().ok())
        })
        .and_then(|header| {
            header.context_close_others_enabled_for_probe(target_index, close_before_validation)
        })
}

#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn rename_tab_after_selection_for_probe(
    window: &NSWindow,
    target_index: usize,
    selected_index: usize,
    name: &str,
) -> bool {
    let Some(id) = tab_id_at(window, target_index) else {
        return false;
    };
    crate::tabmenu::rename_tab_with_prompt_for_probe(window, id, |_| {
        select_tab(window, selected_index).then(|| name.to_owned())
    })
}

/// Repaints the one lightweight header per terminal window when Sparkle's cached badge
/// state changes. This is an event edge, not a polling path.
pub(crate) fn repaint_tab_header_update_badges() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    for window in NSApplication::sharedApplication(mtm).windows() {
        let Some(content) = window
            .contentView()
            .and_then(|view| view.downcast::<WindowContentView>().ok())
        else {
            continue;
        };
        if let Some(header) = content.ivars().header.borrow().as_ref() {
            header.invalidate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SingleTabVisibilityMenuState, content_frames, pane_count_for_model_pump};
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use std::cell::Cell;

    #[test]
    fn window_header_is_one_top_sibling_not_part_of_each_pane() {
        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(1200.0, 800.0));
        let (pane, header) = content_frames(bounds, 45.0);
        assert_eq!(pane.origin, NSPoint::ZERO);
        assert_eq!(pane.size, NSSize::new(1200.0, 755.0));
        assert_eq!(header.origin, NSPoint::new(0.0, 755.0));
        assert_eq!(header.size, NSSize::new(1200.0, 45.0));
        assert_eq!(pane.size.height + header.size.height, bounds.size.height);
    }

    #[test]
    fn impossible_header_heights_cannot_invert_the_pane_tree() {
        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(400.0, 240.0));
        assert_eq!(content_frames(bounds, -1.0).0.size.height, 240.0);
        assert_eq!(content_frames(bounds, f64::NAN).0.size.height, 240.0);
        assert_eq!(content_frames(bounds, 1_000.0).0.size.height, 0.0);
    }

    #[test]
    fn hidden_model_pumps_never_walk_the_split_tree_for_pane_count() {
        let visits = Cell::new(0);
        let hidden_count = pane_count_for_model_pump(false, || {
            visits.set(visits.get() + 1);
            50
        });
        assert_eq!(hidden_count, 1);
        assert_eq!(visits.get(), 0, "hidden tab must not invoke the tree walk");

        let selected_count = pane_count_for_model_pump(true, || {
            visits.set(visits.get() + 1);
            50
        });
        assert_eq!(selected_count, 50);
        assert_eq!(visits.get(), 1, "selected tab counts the split tree once");
    }

    #[test]
    fn tab_bar_menu_only_toggles_an_optional_single_tab_strip() {
        assert_eq!(
            SingleTabVisibilityMenuState::for_window(1, false, false),
            SingleTabVisibilityMenuState::Show
        );
        assert_eq!(
            SingleTabVisibilityMenuState::for_window(1, false, true),
            SingleTabVisibilityMenuState::Hide
        );
        for (tabs, always_show) in [(2, false), (1, true), (3, true)] {
            assert_eq!(
                SingleTabVisibilityMenuState::for_window(tabs, always_show, false),
                SingleTabVisibilityMenuState::Required,
                "tabs={tabs}, always_show={always_show} must reject a latent toggle"
            );
        }
    }
}
