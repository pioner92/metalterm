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
    NSWindowDidBecomeKeyNotification, NSWindowDidChangeOcclusionStateNotification,
    NSWindowDidEndSheetNotification, NSWindowDidResignKeyNotification, NSWindowOrderingMode,
    NSWindowWillBeginSheetNotification, NSWindowWillCloseNotification, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
#[cfg(debug_assertions)]
use objc2_app_kit::{NSDragOperation, NSImage};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString,
};
use objc2_quartz_core::CATransaction;

use crate::tab_controller::{
    RestoredTabRecord, SelectionTransition, TabController, TabRecord, TabStateSnapshot,
};
use crate::tabbar::{HeaderVisibilityPolicy, TabHeaderView, always_show_tabs_setting};
use crate::view::{TerminalView, guard};

#[path = "window_background/closing.rs"]
mod closing;
#[path = "window_background/probes.rs"]
mod probes;
#[path = "window_background/tabs.rs"]
mod tabs;
#[path = "window_background/transfer.rs"]
mod transfer;

pub use closing::*;
pub use probes::*;
pub use tabs::*;
pub(crate) use transfer::*;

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
    /// Last header reservation delivered to the full-size pane tree. A tab-count or zoom
    /// transition leaves the root frame unchanged, so it still needs one subtree layout.
    header_height: Cell<f64>,
    #[cfg(debug_assertions)]
    forced_pane_layouts: Cell<u64>,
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

/// Panic-safe ownership of the one Core Animation transaction used to publish a new tab.
/// A failed or unwinding handoff restores the old visible hierarchy and always returns
/// the CAMetalLayer to ordinary command-buffer presentation.
struct TabHandoffTransaction {
    pane: Retained<TerminalView>,
    incoming: Retained<NSView>,
    previous: Option<Retained<NSView>>,
    open: bool,
}

impl TabHandoffTransaction {
    fn begin(pane: &TerminalView, incoming: &NSView, previous: Option<&NSView>) -> Self {
        pane.set_tab_handoff_transactional(true);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        Self {
            pane: pane.retain(),
            incoming: incoming.retain(),
            previous: previous.map(NSView::retain),
            open: true,
        }
    }

    fn finish(&mut self, publish: bool) {
        if !self.open {
            return;
        }
        self.incoming.setHidden(!publish);
        if let Some(previous) = self.previous.as_ref() {
            previous.setHidden(publish);
        }
        CATransaction::commit();
        self.open = false;
        self.pane.set_tab_handoff_transactional(false);
    }
}

impl Drop for TabHandoffTransaction {
    fn drop(&mut self) {
        self.finish(false);
    }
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

#[cfg(debug_assertions)]
thread_local! {
    /// One-shot destination refusal for the transfer-rollback probe. Preflight makes a
    /// real refusal after extraction unreachable, so only this seam can exercise rollback.
    static FAIL_NEXT_ADOPTION: Cell<bool> = const { Cell::new(false) };
}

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
                if let Some(header) = self.ivars().header.borrow().as_ref() {
                    header.stop_status_animation();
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

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _note: &NSNotification) {
            guard("terminal window became key", || {
                if let Some(window) = self.window() {
                    self.acknowledge_selected_tab_activity(&window);
                }
            });
        }

        #[unsafe(method(windowVisibilityChanged:))]
        fn window_visibility_changed(&self, _note: &NSNotification) {
            guard("terminal window visibility changed", || {
                if let Some(header) = self.ivars().header.borrow().as_ref() {
                    header.sync_status_animation();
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
            header_height: Cell::new(f64::NAN),
            #[cfg(debug_assertions)]
            forced_pane_layouts: Cell::new(0),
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
                Some(NSWindowDidBecomeKeyNotification),
                None,
            );
            center.removeObserver_name_object(
                self.as_ref(),
                Some(NSWindowDidChangeOcclusionStateNotification),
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
                    sel!(windowDidBecomeKey:),
                    Some(NSWindowDidBecomeKeyNotification),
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
                    sel!(windowVisibilityChanged:),
                    Some(NSWindowDidChangeOcclusionStateNotification),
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
        self.layout_children_forcing(false);
    }

    /// Overlays the window-owned header over a full-size selected pane tree.
    ///
    /// The pane subtree is laid out when its outer frame changed or when the caller is a
    /// selection edge (`force_pane_layout`). A hidden wrapper can already hold the final
    /// outer frame while AppKit deferred its subtree, so selection must still force that
    /// pass before a TerminalView restores a full-size drawable — otherwise the new layer
    /// inherits stale geometry and only the window background shows. Forcing it on every
    /// call, as this once did, made each settings broadcast (every slider step, in every
    /// window) walk the whole selected split tree for nothing.
    fn layout_children_forcing(&self, force_pane_layout: bool) {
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
        let frame_changed = wrapper.frame() != pane_frame;
        let header_height_changed =
            self.ivars().header_height.replace(header_height) != header_height;
        if frame_changed {
            wrapper.setFrame(pane_frame);
        }
        if force_pane_layout || frame_changed || header_height_changed {
            // The tab root is intentionally full-size now, so a compact↔expanded header
            // transition no longer changes its frame. Mark the actual split/terminal root
            // dirty explicitly; otherwise AppKit may leave its drawable grid at the old
            // chrome reservation until an unrelated resize.
            if header_height_changed {
                root.setNeedsLayout(true);
            }
            wrapper.setNeedsLayout(true);
            wrapper.layoutSubtreeIfNeeded();
            // `TerminalView` has no `layout` override: with a full-size tab root its
            // frame remains constant while the overlaid header changes height. Refresh
            // the selected tree explicitly so every top leaf receives the new named
            // custom-header reservation before presentation resumes.
            sync_custom_header_geometry(&root);
            #[cfg(debug_assertions)]
            self.ivars()
                .forced_pane_layouts
                .set(self.ivars().forced_pane_layouts.get() + 1);
        }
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
        let header_height = self
            .window()
            .as_deref()
            .map_or(BAND_HEIGHT_FALLBACK, |window| {
                self.desired_header_height_for_count(window, next_tab_count)
            });
        let pane_frame = content_frames(self.bounds(), header_height).0;
        let (_, transition) = {
            let mut tabs = self.ivars().tabs.borrow_mut();
            let Some(tabs) = tabs.as_mut() else {
                return false;
            };
            tabs.push_selected(mtm, pane_frame, pane_root, initial_title.to_owned())
        };
        self.present_new_tab_selection(&window, transition);
        sync_new_tab_admission(&window);
        crate::app::invalidate_window_restoration(&window);
        true
    }

    /// Atomically replaces the substrate under the transparent header when a newly
    /// created tab becomes selected. The incoming root is attached hidden, then made
    /// drawable and presented in the same Core Animation transaction that hides the old
    /// root. No intermediate hierarchy is flushed, and the CAMetalLayer returns to its
    /// ordinary asynchronous presentation mode immediately afterwards.
    fn present_new_tab_selection(&self, window: &NSWindow, transition: SelectionTransition) {
        let incoming = transition
            .selected
            .pane_root()
            .and_then(|root| root.downcast::<TerminalView>().ok());
        let Some(incoming) = incoming else {
            self.present_selection(window, transition, true, false);
            return;
        };

        transition.selected.setHidden(true);
        let header = self.ivars().header.borrow().clone();
        self.addSubview_positioned_relativeTo(
            &transition.selected,
            NSWindowOrderingMode::Below,
            header.as_deref().map(|view| &**view),
        );

        let mut handoff = TabHandoffTransaction::begin(
            &incoming,
            &transition.selected,
            transition.previous.as_deref().map(|view| &**view),
        );
        transition.selected.setHidden(false);
        self.layout_children_forcing(true);
        let ready = incoming.present_initial_frame_transactional();
        // Drawable starvation must never expose a blank incoming layer. A false result
        // restores the already-presented hierarchy in this still-uncommitted transaction.
        handoff.finish(ready);

        if !ready {
            self.present_selection(window, transition, false, false);
            return;
        }
        if let Some(previous) = transition.previous.as_ref() {
            sync_terminals(previous);
        }
        self.sync_public_window_title();
        activate_tab(window, &transition.selected, transition.focus.as_deref());
    }

    /// Completes one selection transaction in the only order that keeps presentation honest.
    ///
    /// The outgoing tab publishes its suspension first, and the flush orders that edge in
    /// Core Animation before another wrapper exposes its live layer; only then does the
    /// incoming wrapper get real geometry, the public title, the first responder and, last,
    /// its panes' caret/focus reports. `attach` inserts a wrapper that is not yet a subview
    /// (a new or adopted tab) under the header; `retire_previous` removes the outgoing
    /// wrapper altogether, which only a detach seed — an identity placeholder — may need.
    fn present_selection(
        &self,
        window: &NSWindow,
        transition: SelectionTransition,
        attach: bool,
        retire_previous: bool,
    ) {
        if let Some(previous) = transition.previous {
            sync_terminals(&previous);
            previous.setHidden(true);
            if retire_previous {
                previous.removeFromSuperview();
            }
        }
        crate::view::flush_presentation_layer_suspension();
        transition.selected.setHidden(false);
        if attach {
            let header = self.ivars().header.borrow().clone();
            self.addSubview_positioned_relativeTo(
                &transition.selected,
                NSWindowOrderingMode::Below,
                header.as_deref().map(|view| &**view),
            );
        }
        self.layout_children_forcing(true);
        self.sync_public_window_title();
        activate_tab(window, &transition.selected, transition.focus.as_deref());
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
        if let Some(window) = self.window() {
            self.present_selection(&window, transition, false, false);
            crate::app::invalidate_window_restoration(&window);
        }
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

    /// Acknowledges completion only after a selection transition is committed. Transfer
    /// extraction is reversible, so its temporary neighbour is deliberately left intact
    /// until the destination accepts the moved tab.
    fn acknowledge_selected_tab_activity(&self, window: &NSWindow) -> bool {
        let changed = self
            .ivars()
            .tabs
            .borrow_mut()
            .as_mut()
            .is_some_and(TabController::acknowledge_selected_activity);
        if changed
            && let Some(header) = self.ivars().header.borrow().as_ref()
            && let Some(tabs) = self.ivars().tabs.borrow().as_ref()
        {
            header.controller_changed(window, tabs);
        }
        changed
    }

    /// Extracts one live tab for another controller without running pane/session teardown.
    /// Also reports whether it was the selected tab, which rollback must restore exactly.
    fn extract_tab(&self, index: usize, allow_last: bool) -> Option<(TabRecord, bool)> {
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
        self.layout_children_forcing(transition.selection_changed);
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
        Some((transition.record, transition.selection_changed))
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
        #[cfg(debug_assertions)]
        if FAIL_NEXT_ADOPTION.with(|fail| fail.replace(false)) {
            return Err(record);
        }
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
        // A detach seed is an identity placeholder with no panes. Hiding it would leave an
        // empty wrapper carrying the live tab's TabId in the window for its whole life.
        self.present_selection(&window, transition, true, seeded);
        sync_new_tab_admission(&window);
        crate::app::invalidate_window_restoration(&window);
        Ok(())
    }

    /// Reinserts an extracted record at its original source slot after a failed
    /// destination attach. The tab never belonged to the destination, so restoring it
    /// here is the whole rollback. A background tab goes back hidden without disturbing
    /// the selection it never owned; a second failure hands the record back to the caller.
    fn reinsert_rolled_back(
        &self,
        record: TabRecord,
        insertion: usize,
        was_selected: bool,
    ) -> Result<(), TabRecord> {
        if was_selected {
            return self.adopt_tab(record, insertion);
        }
        let Some(window) = self.window() else {
            return Err(record);
        };
        let root = record.root.clone();
        {
            let mut tabs = self.ivars().tabs.borrow_mut();
            let Some(tabs) = tabs.as_mut() else {
                return Err(record);
            };
            tabs.insert_detached(insertion, record)?;
        }
        root.setHidden(true);
        let header = self.ivars().header.borrow().clone();
        self.addSubview_positioned_relativeTo(
            &root,
            NSWindowOrderingMode::Below,
            header.as_deref().map(|view| &**view),
        );
        sync_terminals(&root);
        self.layout_children();
        sync_new_tab_admission(&window);
        crate::app::invalidate_window_restoration(&window);
        Ok(())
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
            // Beneath every tab root, not only the selected one. Roots are siblings, so a
            // backdrop slotted under the current selection covered every tab ordered
            // before it: switching to one of those showed the blur instead of its grid.
            self.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, None);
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

fn sync_custom_header_geometry(view: &NSView) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        pane.sync_custom_header_geometry();
        return;
    }
    for child in view.subviews().iter() {
        sync_custom_header_geometry(&child);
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

/// Returns the full-size terminal root and the overlaid window-owned header. Coordinates
/// are AppKit's ordinary y-up points. The Metal root must cover the header so its material
/// substrate remains one renderer-owned surface; the header only intercepts input and
/// paints tab affordances above it.
fn content_frames(bounds: NSRect, header_height: f64) -> (NSRect, NSRect) {
    let height = if header_height.is_finite() {
        header_height.clamp(0.0, bounds.size.height.max(0.0))
    } else {
        0.0
    };
    (
        NSRect::new(
            bounds.origin,
            NSSize::new(bounds.size.width.max(0.0), bounds.size.height.max(0.0)),
        ),
        NSRect::new(
            NSPoint::new(
                bounds.origin.x,
                bounds.origin.y + (bounds.size.height - height).max(0.0),
            ),
            NSSize::new(bounds.size.width.max(0.0), height),
        ),
    )
}

fn packed_colour(packed: u32) -> Retained<NSColor> {
    let [r, g, b, _] = packed.to_be_bytes();
    let channel = |value| f64::from(value) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(r), channel(g), channel(b), 1.0)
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
        assert_eq!(pane.size, NSSize::new(1200.0, 800.0));
        assert_eq!(header.origin, NSPoint::new(0.0, 755.0));
        assert_eq!(header.size, NSSize::new(1200.0, 45.0));
        assert_eq!(
            header.origin.y + header.size.height,
            bounds.origin.y + bounds.size.height
        );
    }

    #[test]
    fn impossible_header_heights_cannot_invert_the_pane_tree() {
        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(400.0, 240.0));
        assert_eq!(content_frames(bounds, -1.0).0.size.height, 240.0);
        assert_eq!(content_frames(bounds, f64::NAN).0.size.height, 240.0);
        assert_eq!(content_frames(bounds, 1_000.0).0.size.height, 240.0);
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
