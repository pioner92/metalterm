//! On-demand window-owned tab header.
//!
//! This is deliberately an ordinary AppKit view owned by the one terminal `NSWindow`.
//! [`TabController`] is the source of truth; the header owns no `CAMetalLayer` or idle
//! main-thread clock, so hidden tabs cannot acquire a drawable merely to paint chrome.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAccessibilityRadioButtonRole,
    NSAccessibilityTabGroupRole, NSAttributedStringNSStringDrawing, NSBezierPath, NSBitmapImageRep,
    NSButton, NSColor, NSControlStateValueOn, NSDeviceRGBColorSpace, NSDragOperation,
    NSDraggingContext, NSDraggingInfo, NSDraggingItem, NSDraggingSession, NSDraggingSource,
    NSEvent, NSEventModifierFlags, NSEventType, NSFocusRingType, NSFont, NSGraphicsContext,
    NSImage, NSLineBreakMode, NSMenu, NSMenuItem, NSMutableParagraphStyle, NSPasteboard,
    NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWindow, NSWindowOcclusionState, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_core_graphics::{CGContext, CGLineCap, CGLineJoin};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSDate, NSDictionary, NSIntersectsRect, NSMutableAttributedString,
    NSNumber, NSPoint, NSPointInRect, NSRange, NSRect, NSRunLoop, NSRunLoopCommonModes, NSString,
    NSTimer, NSUserDefaults,
};
use objc2_quartz_core::{
    CABasicAnimation, CACurrentMediaTime, CADisplayLink, CALayer, CAMediaTiming,
    CAMediaTimingFunction, CATransaction, CATransform3D,
};

use mt_core::Theme;
use mt_gpu::grid::UI_BASE_SCALE;
use mt_gpu::tab_layout::{
    BAND_HEIGHT, LayoutInput, TAB_GAP, TAB_PADDING, TAB_STATUS_DOT_GAP, TAB_STATUS_DOT_WIDTH,
    TabGeometry, TabHit, TabInput, TabLayout,
};

use crate::settings_ui::palette::{Palette, fonts};
use crate::settings_ui::{draw_text_unmeasured, text_width};
use crate::tab_controller::TabController;
use crate::tab_model::TabId;
use crate::view::{guard, guard_with};

#[path = "tabbar/accessibility.rs"]
mod accessibility;
#[path = "tabbar/animation.rs"]
mod animation;
#[path = "tabbar/draw.rs"]
mod draw;
#[path = "tabbar/menus.rs"]
mod menus;
#[path = "tabbar/model_sync.rs"]
mod model_sync;
#[path = "tabbar/motion.rs"]
mod motion;
#[path = "tabbar/native_drag.rs"]
mod native_drag;
#[path = "tabbar/pointer.rs"]
mod pointer;
#[path = "tabbar/probes.rs"]
pub(crate) mod probes;
#[path = "tabbar/status.rs"]
mod status;
#[path = "tabbar/surface.rs"]
mod surface;

use accessibility::*;
use animation::*;
use draw::*;
use model_sync::*;
#[cfg(test)]
use motion::*;
use native_drag::clamp_external_insertion_marker_rect;
#[cfg(any(debug_assertions, test))]
use native_drag::*;
use pointer::*;
use status::*;
use surface::*;

pub(crate) use native_drag::cancel_native_tab_drag_from_window;

/// The space reserved for AppKit's native traffic-light group.
const TRAFFIC_LIGHTS_RESERVED_WIDTH: f64 = 78.0;
/// The original one-session chrome height: one 28-point native hit target at the app's
/// 1.2 base UI scale. The user UI zoom and backing-pixel rounding are applied below.
const COMPACT_HEADER_HEIGHT: f64 = mt_gpu::grid::TITLEBAR_POINTS * UI_BASE_SCALE;
const TAB_RADIUS: f64 = 11.0;
const CLOSE_HIT_WIDTH: f64 = 28.0;
const SETTINGS_GLYPH_SIZE: f64 = 24.0;
const SETTINGS_HIT_SIZE: f64 = 28.0;
const SETTINGS_RIGHT_INSET: f64 = 12.0;
const SETTINGS_ACTION_GAP: f64 = 28.0;
// From the window's right edge to Settings' left hit edge, then the selected gap to the
// trailing tab action. This preserves the exact legacy Settings coordinates.
const SETTINGS_RESERVED_WIDTH: f64 = SETTINGS_RIGHT_INSET
    + SETTINGS_GLYPH_SIZE
    + (SETTINGS_HIT_SIZE - SETTINGS_GLYPH_SIZE) / 2.0
    + SETTINGS_ACTION_GAP;
const CONTROL_VISUAL_INSET: f64 = 3.0;
const CONTROL_RADIUS: f64 = 8.0;
const PLUS_SYMBOL_SIZE: f64 = 16.0;
const OVERVIEW_SYMBOL_SIZE: f64 = 14.0;
const CLOSE_TAB: &str = "Close Tab";
const CLOSE_OTHER_TABS: &str = "Close Other Tabs";
const COPY_TAB_LINK: &str = "Copy Tab Link";
const MOVE_TAB_TO_NEW_WINDOW: &str = "Move Tab to New Window";
const TAB_HOVER_FADE: Duration = Duration::from_millis(200);
const CONTROL_HOVER_FADE: Duration = Duration::from_millis(120);
const CLOSE_FADE: Duration = Duration::from_millis(150);
const SELECTION_FADE: Duration = Duration::from_millis(150);
const DRAG_SLIDE: Duration = Duration::from_millis(150);
const STRUCTURE_SLIDE: Duration = Duration::from_millis(200);
const DROP_MARKER_FADE: Duration = Duration::from_millis(150);
const DETACH_DISTANCE: f64 = 24.0;
/// Conservative first-step delta when no live display-link cadence is available.
const INTERACTION_FRAME_INTERVAL_FALLBACK: f64 = 1.0 / 60.0;
const EDGE_SCROLL_BASE_PPS: f64 = 480.0;
const EDGE_SCROLL_MAX_PPS: f64 = 1_800.0;
const EDGE_SCROLL_RAMP_SECONDS: f64 = 0.7;
const AX_PLUS_TAG: isize = -1;
const AX_SETTINGS_TAG: isize = -2;
const AX_OVERVIEW_TAG: isize = -3;
const INTERNAL_TAB_DRAG_TYPE: &str = "com.metalterm.internal-tab-drag";
const ESCAPE_KEY_CODE: u16 = 53;
const DRAG_PREVIEW_MIN_WIDTH: f64 = 220.0;
const DRAG_PREVIEW_MAX_WIDTH: f64 = 320.0;
const DRAG_PREVIEW_MIN_HEIGHT: f64 = 128.0;
const DRAG_PREVIEW_MAX_HEIGHT: f64 = 200.0;
const DRAG_PREVIEW_WIDTH_FRACTION: f64 = 0.36;
const DRAG_PREVIEW_INSET: f64 = 12.0;
const DRAG_PREVIEW_TAB_TOP: f64 = 6.0;
const DRAG_PREVIEW_RADIUS: f64 = 10.0;
const DRAG_CANCEL_RETURN_EPSILON: f64 = 0.5;

static NEXT_TAB_DRAG_NONCE: AtomicU64 = AtomicU64::new(1);
static NEW_TAB_ADMISSION_REVISION: AtomicU64 = AtomicU64::new(1);

/// One structural policy shared by the host height, visible controls and Accessibility.
/// External drag preview is deliberately a separate presentation flag: hovering a compact
/// one-session destination may reveal insertion geometry but must not resize its grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeaderVisibilityPolicy {
    tab_count: usize,
    always_show_tabs: bool,
    force_show_tabs: bool,
}

impl HeaderVisibilityPolicy {
    pub(crate) fn new(tab_count: usize, always_show_tabs: bool, force_show_tabs: bool) -> Self {
        Self {
            tab_count,
            always_show_tabs,
            force_show_tabs,
        }
    }

    pub(crate) fn current(tab_count: usize, force_show_tabs: bool) -> Self {
        Self::new(tab_count, always_show_tabs_setting(), force_show_tabs)
    }

    #[must_use]
    pub(crate) fn tabs_visible(self) -> bool {
        self.tab_count >= 2 || self.always_show_tabs || self.force_show_tabs
    }

    #[must_use]
    pub(crate) fn tabs_visible_with_preview(self, external_drop_preview: bool) -> bool {
        self.tabs_visible() || external_drop_preview
    }

    #[must_use]
    pub(crate) fn tab_bar_required(self) -> bool {
        self.tab_count != 1 || self.always_show_tabs
    }

    #[must_use]
    pub(crate) fn desired_height(self, ui_zoom: f64, backing_scale: f64) -> f64 {
        let scale = backing_scale.max(1.0);
        let logical = if self.tabs_visible() {
            BAND_HEIGHT
        } else {
            COMPACT_HEADER_HEIGHT
        };
        (logical * ui_zoom * scale).round() / scale
    }
}

/// Invalidates cross-window admission caches after any discrete tab, pane or sheet edge.
/// Pointer updates read this one atomic and only rescan live trees when it changed.
pub(crate) fn advance_new_tab_admission_revision() {
    NEW_TAB_ADMISSION_REVISION.fetch_add(1, Ordering::Relaxed);
}

#[inline]
fn new_tab_admission_revision() -> u64 {
    NEW_TAB_ADMISSION_REVISION.load(Ordering::Relaxed)
}

struct ActiveTabDrag {
    nonce: u64,
    token: Retained<NSString>,
    pasteboard_type: Retained<NSString>,
    source_window: Retained<NSWindow>,
    source_header: usize,
    id: TabId,
    source_window_origin: NSPoint,
    start_screen_point: NSPoint,
    hovered_destination: Option<isize>,
    destination_attempted: bool,
    completed: bool,
}

#[derive(Clone, Copy, Debug)]
struct NativeDragPreviewGeometry {
    frame: NSRect,
    caption: NSRect,
    header: NSRect,
    body: NSRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeDragEndAction {
    Return,
    MoveWindow,
    Detach,
}

#[derive(Clone)]
struct ValidatedTabDrag {
    nonce: u64,
    source_window: Retained<NSWindow>,
    id: TabId,
}

thread_local! {
    static ACTIVE_TAB_DRAG: RefCell<Option<ActiveTabDrag>> = const { RefCell::new(None) };
}

fn menu_item_tab_id(item: &NSMenuItem) -> Option<TabId> {
    let raw = u64::try_from(item.tag()).ok()?;
    TabId::from_raw(raw)
}

pub struct Ivars {
    theme: Cell<Theme>,
    surface: Cell<HeaderSurface>,
    palette: RefCell<Palette>,
    layout: RefCell<TabLayout>,
    labels: RefCell<Vec<String>>,
    tab_inputs: RefCell<Vec<TabInput>>,
    tab_input_scratch: RefCell<Vec<TabInput>>,
    title_runs: RefCell<Vec<Option<TabTitleRun>>>,
    title_run_scratch: RefCell<Vec<Option<TabTitleRun>>>,
    tab_font: RefCell<Retained<NSFont>>,
    settings_font: RefCell<Retained<NSFont>>,
    settings_width: Cell<f64>,
    settings_ink_bounds: Cell<NSRect>,
    label_metrics_dirty: Cell<bool>,
    changed_label_indices: RefCell<Vec<usize>>,
    #[cfg(debug_assertions)]
    title_measurements: Cell<u64>,
    #[cfg(debug_assertions)]
    title_run_builds: Cell<u64>,
    #[cfg(debug_assertions)]
    draw_calls: Cell<u64>,
    metrics_zoom: Cell<f64>,
    selected: Cell<Option<usize>>,
    selected_id: Cell<Option<TabId>>,
    selection_from: Cell<Option<usize>>,
    selection_to: Cell<Option<usize>>,
    selection_from_start: Cell<f64>,
    selection_to_start: Cell<f64>,
    selection_fade: Cell<Fade>,
    hovered: Cell<Option<usize>>,
    tab_hover_fades: RefCell<Vec<Fade>>,
    cross_fades: RefCell<Vec<Fade>>,
    close_target_fade: Cell<Fade>,
    interaction_display_link: RefCell<Option<Retained<CADisplayLink>>>,
    #[cfg(debug_assertions)]
    interaction_display_link_arms: Cell<u64>,
    #[cfg(debug_assertions)]
    interaction_display_link_callbacks: Cell<u64>,
    #[cfg(debug_assertions)]
    interaction_display_link_duration: Cell<f64>,
    #[cfg(debug_assertions)]
    interaction_display_link_target_delta: Cell<f64>,
    status_wake_timer: RefCell<Option<Retained<NSTimer>>>,
    status_layer_container: RefCell<Option<Retained<CALayer>>>,
    status_layer_container_geometry: Cell<Option<StatusLayerContainerGeometry>>,
    status_layer_container_visible: Cell<bool>,
    status_layers: RefCell<Vec<StatusAnimationLayer>>,
    status_layer_generation: Cell<u64>,
    status_style_revision: Cell<u64>,
    #[cfg(debug_assertions)]
    status_surface_visible_override: Cell<Option<bool>>,
    #[cfg(debug_assertions)]
    status_layer_starts: Cell<u64>,
    #[cfg(debug_assertions)]
    status_layer_syncs: Cell<u64>,
    #[cfg(debug_assertions)]
    status_layer_geometry_updates: Cell<u64>,
    #[cfg(debug_assertions)]
    accessibility_frame_syncs: Cell<u64>,
    close_hovered: Cell<bool>,
    plus_hovered: Cell<bool>,
    new_tab_enabled: Cell<bool>,
    overview_hovered: Cell<bool>,
    overview_menu_open: Cell<bool>,
    overview_menu: RefCell<Option<Retained<NSMenu>>>,
    settings_hovered: Cell<bool>,
    pressed_control: Cell<Option<ControlKind>>,
    plus_hover_fade: Cell<Fade>,
    overview_hover_fade: Cell<Fade>,
    settings_hover_fade: Cell<Fade>,
    reduce_motion: Cell<bool>,
    model_generation: Cell<u64>,
    tab_ids: RefCell<Vec<TabId>>,
    tab_activities: RefCell<Vec<crate::tab_controller::TabActivityPresentation>>,
    changed_activity_indices: RefCell<Vec<usize>>,
    structure_slides: RefCell<Vec<Slide>>,
    structure_width_slides: RefCell<Vec<Slide>>,
    structure_fades: RefCell<Vec<Fade>>,
    plus_slide: Cell<Slide>,
    overview_visibility_fade: Cell<Fade>,
    overview_display_rect: Cell<mt_gpu::tab_layout::Rect>,
    pointer_close_width: Cell<Option<f64>>,
    layout_width: Cell<f64>,
    layout_height: Cell<f64>,
    always_show_tabs: Cell<bool>,
    force_show_tabs: Cell<bool>,
    external_drop_insertion: Cell<Option<usize>>,
    external_drop_marker: Cell<Option<DropMarker>>,
    external_drop_admission: Cell<Option<(u64, u64, bool)>>,
    release_structure_seed: RefCell<Option<ReleaseStructureSeed>>,
    drag_elevation: Cell<Option<DragElevation>>,
    drag: Cell<Option<DragState>>,
    drag_ghost_fill: RefCell<Retained<NSColor>>,
    drag_mouse_down: RefCell<Option<Retained<NSEvent>>>,
    drag_edge_direction: Cell<i8>,
    drag_edge_started: Cell<Option<Instant>>,
    drag_edge_last_tick: Cell<Option<Instant>>,
    drag_slides: RefCell<Vec<Slide>>,
    accessibility_buttons: RefCell<Vec<Retained<NSButton>>>,
    accessibility_labels: RefCell<Vec<String>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

/// Retained AppKit text storage for one stable tab label.
///
/// The label, font and truncation style change only with controller/zoom generations.
/// Keeping them here removes `NSString`, attributes-dictionary and paragraph-style creation
/// from 60 Hz hover/drag paints. Only a genuinely changing animated ink updates one attribute.
struct TabTitleRun {
    attributed: Retained<NSMutableAttributedString>,
    ink: Option<Retained<objc2_app_kit::NSColor>>,
}

impl TabTitleRun {
    fn new(text: &str, font: &NSFont) -> Self {
        let style = NSMutableParagraphStyle::new();
        style.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        let attrs = unsafe {
            NSDictionary::from_slices(
                &[
                    objc2_app_kit::NSFontAttributeName,
                    objc2_app_kit::NSParagraphStyleAttributeName,
                ],
                &[
                    &*(font as *const NSFont as *const AnyObject),
                    &*(&*style as *const NSMutableParagraphStyle as *const AnyObject),
                ],
            )
        };
        let source = NSString::from_str(text);
        let attributed = unsafe {
            NSMutableAttributedString::initWithString_attributes(
                NSMutableAttributedString::alloc(),
                &source,
                Some(&attrs),
            )
        };
        Self {
            attributed,
            ink: None,
        }
    }

    fn draw(&mut self, at: NSPoint, rect: Option<NSRect>, ink: &objc2_app_kit::NSColor) {
        let unchanged = self
            .ink
            .as_deref()
            .is_some_and(|current| std::ptr::eq(current, ink));
        if !unchanged {
            let length = self.attributed.length();
            unsafe {
                self.attributed.addAttribute_value_range(
                    objc2_app_kit::NSForegroundColorAttributeName,
                    ink,
                    NSRange::new(0, length),
                );
            }
            self.ink = Some(ink.retain());
        }
        if let Some(rect) = rect {
            self.attributed.drawInRect(rect);
        } else {
            self.attributed.drawAtPoint(at);
        }
    }
}

#[derive(Clone, Copy)]
struct DragState {
    source: usize,
    origin: NSPoint,
    current: NSPoint,
    grab_offset_x: f64,
    target: usize,
    active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlKind {
    Plus,
    Overview,
    Settings,
}

#[derive(Clone, Copy)]
enum LucideSymbol {
    Plus,
    ChevronDown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeaderSnapshot {
    pub theme_key: &'static str,
    pub palette_bg: u32,
    pub palette_fg: u32,
    pub palette_accent: u32,
    pub labels: Vec<String>,
    pub selected: Option<usize>,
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

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTTabHeaderView"]
    #[ivars = Ivars]
    pub struct TabHeaderView;

    unsafe impl NSObjectProtocol for TabHeaderView {}

    unsafe impl NSDraggingSource for TabHeaderView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn dragging_session_source_operation_mask(
            &self,
            _session: &NSDraggingSession,
            context: NSDraggingContext,
        ) -> NSDragOperation {
            if context == NSDraggingContext::WithinApplication {
                NSDragOperation::Move
            } else {
                NSDragOperation::None
            }
        }

        #[unsafe(method(draggingSession:willBeginAtPoint:))]
        fn dragging_session_will_begin(
            &self,
            _session: &NSDraggingSession,
            screen_point: NSPoint,
        ) {
            guard("tab draggingSession:willBeginAtPoint:", || {
                self.update_native_drag_start(screen_point);
            });
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn dragging_session_ended(
            &self,
            _session: &NSDraggingSession,
            screen_point: NSPoint,
            operation: NSDragOperation,
        ) {
            guard("tab draggingSession:endedAtPoint:operation:", || {
                self.finish_native_tab_drag(screen_point, operation);
            });
        }
    }

    impl TabHeaderView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            // AppKit must deliver the activation click to this custom chrome, including
            // tab close targets. Keep the terminal content's focus-only policy separate.
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            // The header explicitly delegates only its empty drag region to
            // `performWindowDragWithEvent:`. Returning false here prevents AppKit's
            // full-size titlebar background gesture from racing a tab-owned drag.
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            guard("tab header drawRect:", || self.draw(dirty));
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            guard("tab header layout", || {
                let _: () = unsafe { msg_send![super(self), layout] };
                if let Some(window) = self.window() {
                    self.rebuild_layout(&window);
                }
            });
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("tab header mouseDown:", || self.mouse_down_inner(event));
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            guard("tab header mouseMoved:", || self.update_hover(event));
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            guard("tab header mouseExited:", || {
                self.finish_pointer_close_series();
                self.clear_hover();
            });
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            guard("tab header updateTrackingAreas", || self.replace_tracking_area());
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            guard("tab header rightMouseDown:", || self.right_mouse_down_inner(event));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            guard("tab header mouseDragged:", || self.mouse_dragged_inner(event));
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            guard("tab header mouseUp:", || self.mouse_up_inner(event));
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            guard("tab header scrollWheel:", || self.scroll_wheel_inner(event));
        }

        #[unsafe(method(draggingEntered:))]
        fn tab_dragging_entered(
            &self,
            sender: &ProtocolObject<dyn NSDraggingInfo>,
        ) -> NSDragOperation {
            guard_with("tab draggingEntered:", NSDragOperation::None, || {
                self.update_external_tab_drag(sender)
            })
        }

        #[unsafe(method(draggingUpdated:))]
        fn tab_dragging_updated(
            &self,
            sender: &ProtocolObject<dyn NSDraggingInfo>,
        ) -> NSDragOperation {
            guard_with("tab draggingUpdated:", NSDragOperation::None, || {
                self.update_external_tab_drag(sender)
            })
        }

        #[unsafe(method(draggingExited:))]
        fn tab_dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            guard("tab draggingExited:", || {
                self.note_drag_over_destination(false);
                self.ivars().external_drop_admission.set(None);
                self.clear_external_drop_preview();
            });
        }

        #[unsafe(method(prepareForDragOperation:))]
        fn tab_prepare_for_drag_operation(
            &self,
            sender: &ProtocolObject<dyn NSDraggingInfo>,
        ) -> bool {
            guard_with("tab prepareForDragOperation:", false, || {
                self.validated_tab_drag(sender).is_some()
                    && self.ivars().external_drop_insertion.get().is_some()
            })
        }

        #[unsafe(method(performDragOperation:))]
        fn tab_perform_drag_operation(
            &self,
            sender: &ProtocolObject<dyn NSDraggingInfo>,
        ) -> bool {
            guard_with("tab performDragOperation:", false, || {
                self.perform_external_tab_drop(sender)
            })
        }

        #[unsafe(method(draggingEnded:))]
        fn tab_dragging_ended(&self, _sender: &ProtocolObject<dyn NSDraggingInfo>) {
            guard("tab draggingEnded:", || {
                self.ivars().external_drop_admission.set(None);
                self.clear_external_drop_preview();
            });
        }

        #[unsafe(method(wantsPeriodicDraggingUpdates))]
        fn wants_periodic_dragging_updates(&self) -> bool {
            true
        }

        /// Borderless accessibility controls are real AppKit children, but pointer
        /// ownership stays entirely in this view so they cannot steal tab drag/hover.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> *mut NSView {
            // `hitTest:` receives a point in the superview's coordinate system. Let
            // AppKit perform that coordinate/visibility test, then collapse any child
            // hit back to the custom header. This keeps AX controls actionable through
            // accessibility while every physical pointer gesture still reaches the
            // header's single drag state machine.
            let hit: *mut NSView = unsafe { msg_send![super(self), hitTest: point] };
            if !hit.is_null() {
                self as *const Self as *mut NSView
            } else {
                std::ptr::null_mut()
            }
        }

        #[unsafe(method(accessibilityControlPressed:))]
        fn accessibility_control_pressed(&self, sender: &NSButton) {
            guard("tab header accessibility press", || match sender.tag() {
                AX_PLUS_TAG => {
                    if !self.ivars().new_tab_enabled.get() {
                        return;
                    }
                    self.with_pressed_control(ControlKind::Plus, || {
                        if let Some(window) = self.window() {
                            crate::app::open_tab(&window);
                        }
                    });
                }
                AX_SETTINGS_TAG => {
                    self.with_pressed_control(ControlKind::Settings, || {
                        if let Some(mtm) = MainThreadMarker::new() {
                            crate::settings_window::open_or_focus(mtm);
                        }
                    });
                }
                AX_OVERVIEW_TAG => {
                    self.with_pressed_control(ControlKind::Overview, || {
                        self.show_all_tabs();
                    });
                }
                index if index >= 0 => self.select_tab(index as usize),
                _ => {}
            });
        }

        #[unsafe(method(selectListedTab:))]
        fn select_listed_tab(&self, sender: &NSMenuItem) {
            guard("selectListedTab:", || {
                let Some(id) = menu_item_tab_id(sender) else {
                    return;
                };
                if let Some(window) = self.window() {
                    let _ = crate::window_background::select_tab_id(&window, id);
                }
            });
        }

        #[unsafe(method(renameContextTab:))]
        fn rename_context_tab(&self, sender: &NSMenuItem) {
            guard("renameContextTab:", || {
                let Some(id) = menu_item_tab_id(sender) else {
                    return;
                };
                if let (Some(mtm), Some(window)) = (MainThreadMarker::new(), self.window()) {
                    crate::tabmenu::rename_tab(mtm, &window, id);
                }
            });
        }

        #[unsafe(method(copyContextTabLink:))]
        fn copy_context_tab_link(&self, sender: &NSMenuItem) {
            guard("copyContextTabLink:", || {
                let Some(id) = menu_item_tab_id(sender) else {
                    return;
                };
                let pasteboard = NSPasteboard::generalPasteboard();
                pasteboard.clearContents();
                pasteboard.setString_forType(
                    &NSString::from_str(&id.deep_link()),
                    unsafe { NSPasteboardTypeString },
                );
            });
        }

        #[unsafe(method(closeContextTab:))]
        fn close_context_tab(&self, sender: &NSMenuItem) {
            guard("closeContextTab:", || {
                let Some(id) = menu_item_tab_id(sender) else {
                    return;
                };
                if let Some(window) = self.window() {
                    crate::close::request_tab_id(&window, id);
                }
            });
        }

        #[unsafe(method(closeOtherContextTabs:))]
        fn close_other_context_tabs(&self, sender: &NSMenuItem) {
            guard("closeOtherContextTabs:", || {
                let Some((window, id)) = self.valid_close_other_context_tabs_target(sender) else {
                    return;
                };
                crate::close::request_other_tabs_except(&window, id);
            });
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> Bool {
            guard_with("tab header validateMenuItem:", Bool::NO, || {
                if item.action() == Some(sel!(closeOtherContextTabs:)) {
                    return Bool::new(self.valid_close_other_context_tabs_target(item).is_some());
                }
                if item.action() == Some(sel!(moveContextTabToNewWindow:)) {
                    return Bool::new(
                        self.window()
                            .is_some_and(|window| crate::app::can_move_tab_to_new_window(&window)),
                    );
                }
                Bool::YES
            })
        }

        #[unsafe(method(moveContextTabToNewWindow:))]
        fn move_context_tab_to_new_window(&self, sender: &NSMenuItem) {
            guard("moveContextTabToNewWindow:", || {
                let Some(id) = menu_item_tab_id(sender) else {
                    return;
                };
                if let Some(window) = self.window() {
                    let _ = crate::app::move_tab_to_new_window(&window, id);
                }
            });
        }

        #[unsafe(method(moveContextTabToWindow:))]
        fn move_context_tab_to_window(&self, sender: &NSMenuItem) {
            guard("moveContextTabToWindow:", || {
                if let Some(window) = self.window() {
                    let _ = crate::tabmenu::move_menu_tab_to_window(&window, sender);
                }
            });
        }

        #[unsafe(method(tickInteractionAnimation:))]
        fn tick_interaction_animation(&self, link: &CADisplayLink) {
            guard("tab header tickInteractionAnimation", || {
                #[cfg(debug_assertions)]
                {
                    self.ivars().interaction_display_link_callbacks.set(
                        self.ivars()
                            .interaction_display_link_callbacks
                            .get()
                            .saturating_add(1),
                    );
                    self.ivars()
                        .interaction_display_link_duration
                        .set(link.duration());
                    self.ivars()
                        .interaction_display_link_target_delta
                        .set((link.targetTimestamp() - link.timestamp()).max(0.0));
                }
                self.advance_interaction_animations();
            });
        }

        #[unsafe(method(wakeStatusFade:))]
        fn wake_status_fade(&self, _timer: &NSTimer) {
            guard("tab header wakeStatusFade", || {
                self.ivars().status_wake_timer.borrow_mut().take();
                self.advance_status_animation();
            });
        }
    }
);

impl TabHeaderView {
    fn valid_close_other_context_tabs_target(
        &self,
        item: &NSMenuItem,
    ) -> Option<(Retained<NSWindow>, TabId)> {
        let id = menu_item_tab_id(item)?;
        let window = self.window()?;
        (!crate::close::confirmation_pending()
            && window.attachedSheet().is_none()
            && crate::window_background::tab_count(&window) > 1
            && crate::window_background::contains_tab_id(&window, id))
        .then_some((window, id))
    }

    pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect, theme: &Theme) -> Retained<Self> {
        let surface = HeaderSurface::current();
        let palette = surface.palette(theme);
        let drag_ghost_fill = drag_ghost_fill(&palette);
        let zoom = crate::settings_ui::zoom();
        let tab_font = fonts::medium(13.0 / UI_BASE_SCALE);
        let settings_font = fonts::body(SETTINGS_GLYPH_SIZE / UI_BASE_SCALE);
        let settings_width = text_width("⚙", &settings_font, &palette.fg);
        let settings_ink_bounds = settings_glyph_ink_bounds(&settings_font, &palette.fg);
        let this = Self::alloc(mtm).set_ivars(Ivars {
            theme: Cell::new(*theme),
            surface: Cell::new(surface),
            palette: RefCell::new(palette),
            layout: RefCell::new(TabLayout::new()),
            labels: RefCell::new(Vec::new()),
            tab_inputs: RefCell::new(Vec::new()),
            tab_input_scratch: RefCell::new(Vec::new()),
            title_runs: RefCell::new(Vec::new()),
            title_run_scratch: RefCell::new(Vec::new()),
            tab_font: RefCell::new(tab_font),
            settings_font: RefCell::new(settings_font),
            settings_width: Cell::new(settings_width),
            settings_ink_bounds: Cell::new(settings_ink_bounds),
            label_metrics_dirty: Cell::new(true),
            changed_label_indices: RefCell::new(Vec::new()),
            #[cfg(debug_assertions)]
            title_measurements: Cell::new(0),
            #[cfg(debug_assertions)]
            title_run_builds: Cell::new(0),
            #[cfg(debug_assertions)]
            draw_calls: Cell::new(0),
            metrics_zoom: Cell::new(zoom),
            selected: Cell::new(None),
            selected_id: Cell::new(None),
            selection_from: Cell::new(None),
            selection_to: Cell::new(None),
            selection_from_start: Cell::new(0.0),
            selection_to_start: Cell::new(0.0),
            selection_fade: Cell::new(Fade::OFF),
            hovered: Cell::new(None),
            tab_hover_fades: RefCell::new(Vec::new()),
            cross_fades: RefCell::new(Vec::new()),
            close_target_fade: Cell::new(Fade::OFF),
            interaction_display_link: RefCell::new(None),
            #[cfg(debug_assertions)]
            interaction_display_link_arms: Cell::new(0),
            #[cfg(debug_assertions)]
            interaction_display_link_callbacks: Cell::new(0),
            #[cfg(debug_assertions)]
            interaction_display_link_duration: Cell::new(0.0),
            #[cfg(debug_assertions)]
            interaction_display_link_target_delta: Cell::new(0.0),
            status_wake_timer: RefCell::new(None),
            status_layer_container: RefCell::new(None),
            status_layer_container_geometry: Cell::new(None),
            status_layer_container_visible: Cell::new(false),
            status_layers: RefCell::new(Vec::new()),
            status_layer_generation: Cell::new(0),
            status_style_revision: Cell::new(0),
            #[cfg(debug_assertions)]
            status_surface_visible_override: Cell::new(None),
            #[cfg(debug_assertions)]
            status_layer_starts: Cell::new(0),
            #[cfg(debug_assertions)]
            status_layer_syncs: Cell::new(0),
            #[cfg(debug_assertions)]
            status_layer_geometry_updates: Cell::new(0),
            #[cfg(debug_assertions)]
            accessibility_frame_syncs: Cell::new(0),
            close_hovered: Cell::new(false),
            plus_hovered: Cell::new(false),
            new_tab_enabled: Cell::new(true),
            overview_hovered: Cell::new(false),
            overview_menu_open: Cell::new(false),
            overview_menu: RefCell::new(None),
            settings_hovered: Cell::new(false),
            pressed_control: Cell::new(None),
            plus_hover_fade: Cell::new(Fade::OFF),
            overview_hover_fade: Cell::new(Fade::OFF),
            settings_hover_fade: Cell::new(Fade::OFF),
            reduce_motion: Cell::new(
                NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
            ),
            model_generation: Cell::new(u64::MAX),
            tab_ids: RefCell::new(Vec::new()),
            tab_activities: RefCell::new(Vec::new()),
            changed_activity_indices: RefCell::new(Vec::new()),
            structure_slides: RefCell::new(Vec::new()),
            structure_width_slides: RefCell::new(Vec::new()),
            structure_fades: RefCell::new(Vec::new()),
            plus_slide: Cell::new(Slide::REST),
            overview_visibility_fade: Cell::new(Fade::OFF),
            overview_display_rect: Cell::new(mt_gpu::tab_layout::Rect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            }),
            pointer_close_width: Cell::new(None),
            layout_width: Cell::new(frame.size.width),
            layout_height: Cell::new(frame.size.height),
            always_show_tabs: Cell::new(always_show_tabs_setting()),
            force_show_tabs: Cell::new(false),
            external_drop_insertion: Cell::new(None),
            external_drop_marker: Cell::new(None),
            external_drop_admission: Cell::new(None),
            release_structure_seed: RefCell::new(None),
            drag_elevation: Cell::new(None),
            drag: Cell::new(None),
            drag_ghost_fill: RefCell::new(drag_ghost_fill),
            drag_mouse_down: RefCell::new(None),
            drag_edge_direction: Cell::new(0),
            drag_edge_started: Cell::new(None),
            drag_edge_last_tick: Cell::new(None),
            drag_slides: RefCell::new(Vec::new()),
            accessibility_buttons: RefCell::new(Vec::new()),
            accessibility_labels: RefCell::new(Vec::new()),
            tracking_area: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // Keep the ordinary event-driven tab chrome on AppKit's original non-layer-backed
        // startup path. The first visible continuous status enables backing lazily so an
        // idle header pays no Core Animation allocation or initial compositing setup.
        this.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
        let drag_type = NSString::from_str(INTERNAL_TAB_DRAG_TYPE);
        this.registerForDraggedTypes(&NSArray::from_slice(&[&*drag_type]));
        this
    }

    /// Updates colours and applies a real UI-scale edge immediately. Tab/title changes
    /// are supplied independently by the controller generation, keeping ordinary theme
    /// broadcasts from rebuilding geometry.
    pub(crate) fn sync(&self, theme: &Theme) {
        let theme_changed = self.ivars().theme.get() != *theme;
        let surface = HeaderSurface::current();
        let surface_changed = self.ivars().surface.replace(surface) != surface;
        let zoom_changed = self.ivars().metrics_zoom.get() != crate::settings_ui::zoom();
        let always_show_tabs = always_show_tabs_setting();
        let always_show_changed =
            self.ivars().always_show_tabs.replace(always_show_tabs) != always_show_tabs;
        if !theme_changed && !surface_changed && !zoom_changed && !always_show_changed {
            return;
        }
        if theme_changed || surface_changed {
            self.ivars().theme.set(*theme);
            let palette = surface.palette(theme);
            *self.ivars().drag_ghost_fill.borrow_mut() = drag_ghost_fill(&palette);
            *self.ivars().palette.borrow_mut() = palette;
            self.ivars()
                .status_style_revision
                .set(self.ivars().status_style_revision.get().wrapping_add(1));
        }
        if zoom_changed || always_show_changed {
            if always_show_changed {
                self.finish_pointer_close_series();
                self.clear_hover();
            }
            if let Some(window) = self.window() {
                self.rebuild_layout(&window);
                self.sync_accessibility_controls();
            } else {
                self.ivars().label_metrics_dirty.set(true);
            }
        }
        self.sync_status_animation();
        self.invalidate();
    }

    /// Schedules one normal AppKit paint.  There is no retained display machinery.
    pub(crate) fn invalidate(&self) {
        self.setNeedsDisplay(true);
    }

    /// Publishes one cached capacity edge. Pane/tab mutations refresh it explicitly, so
    /// draw, hover, hit testing and accessibility never walk every retained pane.
    pub(crate) fn set_new_tab_enabled(&self, enabled: bool) {
        // A pane-count edge can change whether a multi-pane tab fits while the ordinary
        // one-pane plus remains enabled. Force the next cross-window drag update to use
        // the exact transfer preflight again even when this boolean itself did not move.
        self.ivars().external_drop_admission.set(None);
        if self.ivars().new_tab_enabled.replace(enabled) == enabled {
            return;
        }
        if !enabled {
            self.ivars().plus_hovered.set(false);
            self.ivars().plus_hover_fade.set(Fade::OFF);
            if self.ivars().pressed_control.get() == Some(ControlKind::Plus) {
                self.ivars().pressed_control.set(None);
            }
        }
        if let Some(button) = self
            .ivars()
            .accessibility_buttons
            .borrow()
            .get(self.ivars().labels.borrow().len())
        {
            sync_new_tab_button_enabled(button, enabled);
        }
        self.invalidate();
    }

    /// Cancels only pointer-owned transient state when the window resigns key or closes.
    /// Selection/structure fades may finish normally, but no drag ghost or close hover can
    /// survive into the next activation.
    pub(crate) fn cancel_pointer_interaction(&self) {
        self.finish_pointer_close_series();
        self.clear_external_drop_preview();
        self.ivars().drag.set(None);
        self.ivars().drag_mouse_down.borrow_mut().take();
        self.reset_drag_slides();
        self.clear_hover();
        // A background/closing window should not keep a short-lived display link merely
        // to finish pixels nobody can see.
        self.finish_all_motion();
        self.invalidate();
    }

    pub(crate) fn sync_accessibility_motion(&self) {
        let reduced = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        if self.ivars().reduce_motion.replace(reduced) != reduced {
            if reduced {
                self.finish_all_motion();
            }
            self.sync_status_animation();
            self.invalidate();
        }
    }

    pub(crate) fn snapshot(&self) -> HeaderSnapshot {
        let ivars = self.ivars();
        let layout = ivars.layout.borrow();
        let palette = ivars.palette.borrow();
        HeaderSnapshot {
            theme_key: ivars.theme.get().key,
            palette_bg: packed_srgb(&palette.bg),
            palette_fg: packed_srgb(&palette.fg),
            palette_accent: packed_srgb(&palette.accent),
            labels: ivars.labels.borrow().clone(),
            selected: ivars.selected.get(),
            motion_active: self.structure_animation_active(),
            moving_tabs: ivars
                .structure_slides
                .borrow()
                .iter()
                .filter(|slide| slide.active())
                .count(),
            appearing_tabs: ivars
                .structure_fades
                .borrow()
                .iter()
                .filter(|fade| fade.active())
                .count(),
            plus_moving: ivars.plus_slide.get().active(),
            overflow: layout.has_overflow(),
            scroll_offset_milli: (layout.scroll_offset() * 1_000.0).round() as i64,
            max_scroll_milli: (layout.max_scroll() * 1_000.0).round() as i64,
            viewport_anchor: layout
                .scroll_anchor()
                .map(|anchor| (anchor.index, (anchor.offset * 1_000.0).round() as i64)),
            tab_widths_milli: layout
                .tabs()
                .iter()
                .map(|tab| (tab.rect.width * 1_000.0).round() as i64)
                .collect(),
            band_height_milli: (layout.band_rect().height * 1_000.0).round() as i64,
            tab_height_milli: layout
                .tabs()
                .first()
                .map_or(0, |tab| (tab.rect.height * 1_000.0).round() as i64),
            plus_rect_milli: rect_milli(layout.plus_rect()),
            overview_rect_milli: rect_milli(layout.overview_rect()),
            title_measurements: {
                #[cfg(debug_assertions)]
                {
                    ivars.title_measurements.get()
                }
                #[cfg(not(debug_assertions))]
                {
                    0
                }
            },
            title_run_builds: {
                #[cfg(debug_assertions)]
                {
                    ivars.title_run_builds.get()
                }
                #[cfg(not(debug_assertions))]
                {
                    0
                }
            },
            draw_calls: {
                #[cfg(debug_assertions)]
                {
                    ivars.draw_calls.get()
                }
                #[cfg(not(debug_assertions))]
                {
                    0
                }
            },
        }
    }
}

fn packed_srgb(colour: &NSColor) -> u32 {
    let byte = |component: f64| (component * 255.0).round().clamp(0.0, 255.0) as u32;
    (byte(colour.redComponent()) << 24)
        | (byte(colour.greenComponent()) << 16)
        | (byte(colour.blueComponent()) << 8)
        | byte(colour.alphaComponent())
}

fn rect_milli(rect: mt_gpu::tab_layout::Rect) -> (i64, i64, i64, i64) {
    (
        (rect.x * 1_000.0).round() as i64,
        (rect.y * 1_000.0).round() as i64,
        (rect.width * 1_000.0).round() as i64,
        (rect.height * 1_000.0).round() as i64,
    )
}

#[cfg(debug_assertions)]
fn ns_rect_milli(rect: NSRect) -> (i64, i64, i64, i64) {
    (
        (rect.origin.x * 1_000.0).round() as i64,
        (rect.origin.y * 1_000.0).round() as i64,
        (rect.size.width * 1_000.0).round() as i64,
        (rect.size.height * 1_000.0).round() as i64,
    )
}

#[must_use]
pub(crate) fn native_strip_visible(window: &NSWindow) -> bool {
    window
        .tabGroup()
        .is_some_and(|group| group.isTabBarVisible())
}

fn window_scale(view: &TabHeaderView) -> f64 {
    view.window()
        .map_or(1.0, |window| window.backingScaleFactor())
        .max(1.0)
}

pub(crate) fn always_show_tabs_setting() -> bool {
    mt_gpu::settings_store::shared()
        .borrow()
        .get(mt_core::Field::WindowAlwaysShowTabs)
        .as_bool()
        .unwrap_or(false)
}

#[cfg(test)]
#[path = "tabbar/tests.rs"]
mod tests;
