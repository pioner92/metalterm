//! On-demand window-owned tab header.
//!
//! This is deliberately an ordinary AppKit view owned by the one terminal `NSWindow`.
//! [`TabController`] is the source of truth; the header has neither a Metal layer nor an
//! idle clock, so hidden tabs cannot acquire a drawable merely to paint chrome.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAccessibilityRadioButtonRole,
    NSAccessibilityTabGroupRole, NSAttributedStringNSStringDrawing, NSBezierPath, NSButton,
    NSColor, NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSFocusRingType, NSFont,
    NSFontWeightMedium, NSGraphicsContext, NSImage, NSImageSymbolConfiguration, NSLineBreakMode,
    NSMenu, NSMenuItem, NSMutableParagraphStyle, NSPasteboard, NSPasteboardTypeString,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_graphics::{CGContext, CGLineCap};
use objc2_foundation::{
    MainThreadMarker, NSDictionary, NSMutableAttributedString, NSPoint, NSPointInRect, NSRange,
    NSRect, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSUserDefaults,
};

use mt_core::Theme;
use mt_gpu::grid::UI_BASE_SCALE;
use mt_gpu::tab_layout::{
    BAND_HEIGHT, LayoutInput, TAB_GAP, TAB_PADDING, TabGeometry, TabHit, TabInput, TabLayout,
};

use crate::settings_ui::palette::{Palette, fonts};
use crate::settings_ui::{draw_text_unmeasured, text_width};
use crate::tab_controller::TabController;
use crate::tab_model::TabId;
use crate::view::guard;

/// The space occupied by the traffic lights after `app::reposition_traffic_lights`.
const TRAFFIC_LIGHTS_RESERVED_WIDTH: f64 = 78.0;
const TAB_RADIUS: f64 = 11.0;
const CLOSE_HIT_WIDTH: f64 = 28.0;
const SETTINGS_GLYPH_SIZE: f64 = 24.0;
const SETTINGS_HIT_SIZE: f64 = 34.0;
const SETTINGS_RIGHT_INSET: f64 = 12.0;
const SETTINGS_RESERVED_WIDTH: f64 = 52.0;
const OVERVIEW_GLYPH: &str = "⌄";
const CONTROL_VISUAL_INSET: f64 = 3.0;
const CONTROL_RADIUS: f64 = 8.0;
const PLUS_SYMBOL_SIZE: f64 = 16.0;
const OVERVIEW_SYMBOL_SIZE: f64 = 14.0;
const SETTINGS_SYMBOL_SIZE: f64 = 16.0;
const CLOSE_TAB: &str = "Close Tab";
const CLOSE_OTHER_TABS: &str = "Close Other Tabs";
const COPY_TAB_LINK: &str = "Copy Tab Link";
const TAB_HOVER_FADE: Duration = Duration::from_millis(200);
const CLOSE_FADE: Duration = Duration::from_millis(150);
const SELECTION_FADE: Duration = Duration::from_millis(150);
const DRAG_SLIDE: Duration = Duration::from_millis(150);
const STRUCTURE_SLIDE: Duration = Duration::from_millis(200);
const DETACH_VERTICAL_DISTANCE: f64 = 24.0;
const HOVER_FRAME_INTERVAL: f64 = 1.0 / 60.0;
const EDGE_SCROLL_BASE_PPS: f64 = 480.0;
const EDGE_SCROLL_MAX_PPS: f64 = 1_800.0;
const EDGE_SCROLL_RAMP_SECONDS: f64 = 0.7;
const AX_PLUS_TAG: isize = -1;
const AX_SETTINGS_TAG: isize = -2;
const AX_OVERVIEW_TAG: isize = -3;

fn menu_item_tab_id(item: &NSMenuItem) -> Option<TabId> {
    let raw = u64::try_from(item.tag()).ok()?;
    TabId::from_raw(raw)
}

pub struct Ivars {
    theme: Cell<Theme>,
    palette: RefCell<Palette>,
    layout: RefCell<TabLayout>,
    labels: RefCell<Vec<String>>,
    tab_inputs: RefCell<Vec<TabInput>>,
    tab_input_scratch: RefCell<Vec<TabInput>>,
    title_runs: RefCell<Vec<Option<TabTitleRun>>>,
    title_run_scratch: RefCell<Vec<Option<TabTitleRun>>>,
    tab_font: RefCell<Retained<NSFont>>,
    plus_font: RefCell<Retained<NSFont>>,
    overview_font: RefCell<Retained<NSFont>>,
    settings_font: RefCell<Retained<NSFont>>,
    plus_width: Cell<f64>,
    overview_width: Cell<f64>,
    settings_width: Cell<f64>,
    plus_images: RefCell<[Option<Retained<NSImage>>; 2]>,
    overview_images: RefCell<[Option<Retained<NSImage>>; 2]>,
    settings_images: RefCell<[Option<Retained<NSImage>>; 2]>,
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
    animation_timer: RefCell<Option<Retained<NSTimer>>>,
    close_hovered: Cell<bool>,
    plus_hovered: Cell<bool>,
    overview_hovered: Cell<bool>,
    overview_menu_open: Cell<bool>,
    settings_hovered: Cell<bool>,
    pressed_control: Cell<Option<ControlKind>>,
    plus_hover_fade: Cell<Fade>,
    overview_hover_fade: Cell<Fade>,
    settings_hover_fade: Cell<Fade>,
    reduce_motion: Cell<bool>,
    model_generation: Cell<u64>,
    tab_ids: RefCell<Vec<TabId>>,
    structure_slides: RefCell<Vec<Slide>>,
    structure_fades: RefCell<Vec<Fade>>,
    plus_slide: Cell<Slide>,
    suppress_next_structure_animation: Cell<bool>,
    drag: Cell<Option<DragState>>,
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
struct Slide {
    value: f64,
    from: f64,
    target: f64,
    started: Option<Instant>,
}

impl Slide {
    const REST: Self = Self {
        value: 0.0,
        from: 0.0,
        target: 0.0,
        started: None,
    };

    fn aim(mut self, target: f64, now: Instant) -> Self {
        self = self.advance(now);
        if (self.target - target).abs() < f64::EPSILON {
            return self;
        }
        self.from = self.value;
        self.target = target;
        self.started = if (self.value - target).abs() < f64::EPSILON {
            None
        } else {
            Some(now)
        };
        self
    }

    fn advance(self, now: Instant) -> Self {
        self.advance_over(now, DRAG_SLIDE)
    }

    fn advance_over(mut self, now: Instant, duration: Duration) -> Self {
        let Some(started) = self.started else {
            return self;
        };
        if duration.is_zero() {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        let linear = now.duration_since(started).as_secs_f64() / duration.as_secs_f64();
        if linear >= 1.0 {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        let t = linear.clamp(0.0, 1.0);
        let eased = t * t * (3.0 - 2.0 * t);
        self.value = self.from + (self.target - self.from) * eased;
        self
    }

    fn from_offset(offset: f64, now: Instant) -> Self {
        Self {
            value: offset,
            from: offset,
            target: 0.0,
            started: (offset.abs() > f64::EPSILON).then_some(now),
        }
    }

    fn active(self) -> bool {
        self.started.is_some()
    }
}

/// One finite opacity transition. The timer that advances these exists only while at
/// least one transition is in flight, so an idle tab header has no animation wakeups.
#[derive(Clone, Copy)]
struct Fade {
    value: f64,
    from: f64,
    target: f64,
    started: Option<Instant>,
}

impl Fade {
    const OFF: Self = Self {
        value: 0.0,
        from: 0.0,
        target: 0.0,
        started: None,
    };

    fn from_value(value: f64, target: f64, now: Instant) -> Self {
        let value = value.clamp(0.0, 1.0);
        let target = target.clamp(0.0, 1.0);
        Self {
            value,
            from: value,
            target,
            started: ((value - target).abs() > f64::EPSILON).then_some(now),
        }
    }

    fn aim(mut self, target: f64, now: Instant, duration: Duration) -> Self {
        self = self.advance(now, duration);
        let target = target.clamp(0.0, 1.0);
        if duration.is_zero() {
            self.value = target;
            self.from = target;
            self.target = target;
            self.started = None;
            return self;
        }
        if (self.target - target).abs() < f64::EPSILON {
            return self;
        }
        self.from = self.value;
        self.target = target;
        self.started = if (self.value - target).abs() < f64::EPSILON {
            None
        } else {
            Some(now)
        };
        self
    }

    fn advance(mut self, now: Instant, duration: Duration) -> Self {
        let Some(started) = self.started else {
            return self;
        };
        if duration.is_zero() {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        let linear = now.duration_since(started).as_secs_f64() / duration.as_secs_f64();
        if linear >= 1.0 {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        // Smoothstep has zero velocity at both ends, avoiding a visible snap when the
        // pointer reverses direction during a fade.
        let t = linear.clamp(0.0, 1.0);
        let eased = t * t * (3.0 - 2.0 * t);
        self.value = self.from + (self.target - self.from) * eased;
        self
    }

    fn active(self) -> bool {
        self.started.is_some()
    }
}

fn close_fade_after_tab_change(
    previous: Option<usize>,
    current: Option<usize>,
    fade: Fade,
) -> Fade {
    if previous == current { fade } else { Fade::OFF }
}

fn aim_tab_fades(fades: &mut [Fade], hovered: Option<usize>, now: Instant, duration: Duration) {
    for (index, fade) in fades.iter_mut().enumerate() {
        *fade = fade.aim(
            if hovered == Some(index) { 1.0 } else { 0.0 },
            now,
            duration,
        );
    }
}

fn remap_tab_fades(old_ids: &[TabId], new_ids: &[TabId], old_fades: &[Fade]) -> Vec<Fade> {
    new_ids
        .iter()
        .map(|id| {
            old_ids
                .iter()
                .position(|candidate| candidate == id)
                .and_then(|index| old_fades.get(index).copied())
                .unwrap_or(Fade::OFF)
        })
        .collect()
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

    impl TabHeaderView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            // The header explicitly delegates only its empty drag region to
            // `performWindowDragWithEvent:`. Returning false here prevents AppKit's
            // full-size titlebar background gesture from racing a tab-owned drag.
            false
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("tab header drawRect:", || self.draw());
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
            guard("tab header mouseExited:", || self.clear_hover());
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
                let Some(id) = menu_item_tab_id(sender) else {
                    return;
                };
                if let Some(window) = self.window() {
                    crate::close::request_other_tabs_except(&window, id);
                }
            });
        }

        #[unsafe(method(tickInteractionAnimation))]
        fn tick_interaction_animation(&self) {
            guard("tab header tickInteractionAnimation", || {
                self.advance_interaction_animations();
            });
        }
    }
);

impl TabHeaderView {
    pub(crate) fn new(mtm: MainThreadMarker, frame: NSRect, theme: &Theme) -> Retained<Self> {
        let palette = Palette::for_theme(theme);
        let zoom = crate::settings_ui::zoom();
        let tab_font = fonts::medium(13.0 / UI_BASE_SCALE);
        let plus_font = fonts::medium(17.0 / UI_BASE_SCALE);
        let overview_font = fonts::medium(16.0 / UI_BASE_SCALE);
        let settings_font = fonts::body(SETTINGS_GLYPH_SIZE / UI_BASE_SCALE);
        let plus_width = text_width("+", &plus_font, &palette.fg);
        let overview_width = text_width(OVERVIEW_GLYPH, &overview_font, &palette.fg);
        let settings_width = text_width("⚙", &settings_font, &palette.fg);
        let plus_images = control_symbol_pair("plus", "New Tab", PLUS_SYMBOL_SIZE * zoom, &palette);
        let overview_images = control_symbol_pair(
            "chevron.down",
            "Show All Tabs",
            OVERVIEW_SYMBOL_SIZE * zoom,
            &palette,
        );
        let settings_images = control_symbol_pair(
            "gearshape",
            "Settings",
            SETTINGS_SYMBOL_SIZE * zoom,
            &palette,
        );
        let this = Self::alloc(mtm).set_ivars(Ivars {
            theme: Cell::new(*theme),
            palette: RefCell::new(palette),
            layout: RefCell::new(TabLayout::new()),
            labels: RefCell::new(Vec::new()),
            tab_inputs: RefCell::new(Vec::new()),
            tab_input_scratch: RefCell::new(Vec::new()),
            title_runs: RefCell::new(Vec::new()),
            title_run_scratch: RefCell::new(Vec::new()),
            tab_font: RefCell::new(tab_font),
            plus_font: RefCell::new(plus_font),
            overview_font: RefCell::new(overview_font),
            settings_font: RefCell::new(settings_font),
            plus_width: Cell::new(plus_width),
            overview_width: Cell::new(overview_width),
            settings_width: Cell::new(settings_width),
            plus_images: RefCell::new(plus_images),
            overview_images: RefCell::new(overview_images),
            settings_images: RefCell::new(settings_images),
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
            animation_timer: RefCell::new(None),
            close_hovered: Cell::new(false),
            plus_hovered: Cell::new(false),
            overview_hovered: Cell::new(false),
            overview_menu_open: Cell::new(false),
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
            structure_slides: RefCell::new(Vec::new()),
            structure_fades: RefCell::new(Vec::new()),
            plus_slide: Cell::new(Slide::REST),
            suppress_next_structure_animation: Cell::new(false),
            drag: Cell::new(None),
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
        this.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
        this
    }

    /// Updates colours and applies a real UI-scale edge immediately. Tab/title changes
    /// are supplied independently by the controller generation, keeping ordinary theme
    /// broadcasts from rebuilding geometry.
    pub(crate) fn sync(&self, theme: &Theme) {
        let theme_changed = self.ivars().theme.get() != *theme;
        let zoom_changed = self.ivars().metrics_zoom.get() != crate::settings_ui::zoom();
        if !theme_changed && !zoom_changed {
            return;
        }
        if theme_changed {
            self.ivars().theme.set(*theme);
            *self.ivars().palette.borrow_mut() = Palette::for_theme(theme);
            self.refresh_control_symbols();
        }
        if zoom_changed {
            if let Some(window) = self.window() {
                self.rebuild_layout(&window);
                self.sync_accessibility_controls();
            } else {
                self.ivars().label_metrics_dirty.set(true);
            }
        }
        self.invalidate();
    }

    fn refresh_control_symbols(&self) {
        let zoom = crate::settings_ui::zoom();
        let palette = self.ivars().palette.borrow();
        *self.ivars().plus_images.borrow_mut() =
            control_symbol_pair("plus", "New Tab", PLUS_SYMBOL_SIZE * zoom, &palette);
        *self.ivars().overview_images.borrow_mut() = control_symbol_pair(
            "chevron.down",
            "Show All Tabs",
            OVERVIEW_SYMBOL_SIZE * zoom,
            &palette,
        );
        *self.ivars().settings_images.borrow_mut() = control_symbol_pair(
            "gearshape",
            "Settings",
            SETTINGS_SYMBOL_SIZE * zoom,
            &palette,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_control_symbol(
        &self,
        images: &RefCell<[Option<Retained<NSImage>>; 2]>,
        rect: mt_gpu::tab_layout::Rect,
        size: f64,
        hover: f64,
        fallback: &str,
        fallback_font: &RefCell<Retained<NSFont>>,
        fallback_width: f64,
        base_ink: &NSColor,
        hover_ink: &NSColor,
    ) {
        let images = images.borrow();
        if let Some(image) = images[usize::from(hover > 0.0)].as_ref() {
            image.drawInRect(NSRect::new(
                NSPoint::new(
                    rect.x + (rect.width - size) / 2.0,
                    rect.y + (rect.height - size) / 2.0,
                ),
                objc2_foundation::NSSize::new(size, size),
            ));
            return;
        }
        let font = fallback_font.borrow();
        let ink = Palette::mix(base_ink, hover_ink, hover);
        draw_text_unmeasured(
            fallback,
            NSPoint::new(
                rect.x + (rect.width - fallback_width) / 2.0,
                rect.y + (rect.height - font.pointSize()) / 2.0,
            ),
            &font,
            &ink,
        );
    }

    /// Schedules one normal AppKit paint.  There is no retained display machinery.
    pub(crate) fn invalidate(&self) {
        self.setNeedsDisplay(true);
    }

    /// Cancels only pointer-owned transient state when the window resigns key or closes.
    /// Selection/structure fades may finish normally, but no drag ghost or close hover can
    /// survive into the next activation.
    pub(crate) fn cancel_pointer_interaction(&self) {
        self.ivars().drag.set(None);
        self.ivars().drag_mouse_down.borrow_mut().take();
        self.reset_drag_slides();
        self.clear_hover();
        // A background/closing window should not keep a short-lived run-loop timer merely
        // to finish pixels nobody can see.
        self.finish_all_motion();
        self.invalidate();
    }

    pub(crate) fn sync_accessibility_motion(&self) {
        let reduced = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        if self.ivars().reduce_motion.replace(reduced) != reduced && reduced {
            self.finish_all_motion();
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

    #[cfg(debug_assertions)]
    pub(crate) fn perform_accessibility_tab_action_for_probe(&self, index: usize) -> bool {
        let button = {
            let buttons = self.ivars().accessibility_buttons.borrow();
            let Some(button) = buttons.get(index) else {
                return false;
            };
            button.clone()
        };
        // Exercise NSControl's real target/action dispatch, exactly as VoiceOver's
        // default press action does, rather than calling the selection helper directly.
        unsafe { button.performClick(None) };
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn accessibility_controls_for_probe(&self) -> Vec<(isize, bool, bool)> {
        self.ivars()
            .accessibility_buttons
            .borrow()
            .iter()
            .map(|button| {
                (
                    button.tag(),
                    button.isHidden(),
                    !button.refusesFirstResponder(),
                )
            })
            .collect()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn tab_center_in_window_for_probe(&self, index: usize) -> Option<NSPoint> {
        let rect = self.rendered_tab_rect(index)?;
        Some(self.convertPoint_toView(
            NSPoint::new(
                rect.origin.x + rect.size.width / 2.0,
                rect.origin.y + rect.size.height / 2.0,
            ),
            None,
        ))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn drag_snapshot_for_probe(&self) -> Option<(usize, usize, bool)> {
        self.ivars()
            .drag
            .get()
            .map(|drag| (drag.source, drag.target, drag.active))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn scroll_to_for_probe(&self, offset: f64) -> bool {
        let changed = self.ivars().layout.borrow_mut().set_scroll_offset(offset);
        if changed {
            self.sync_accessibility_frames();
            self.invalidate();
        }
        changed
    }

    #[cfg(debug_assertions)]
    pub(crate) fn force_full_metric_rebuild_for_probe(&self) -> bool {
        let Some(window) = self.window() else {
            return false;
        };
        self.ivars().label_metrics_dirty.set(true);
        let anchor = self.scroll_anchor();
        self.rebuild_layout_geometry(&window, false, anchor);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_all_tabs_menu_item_for_probe(&self, index: usize) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some((menu, _)) = self.build_all_tabs_menu(mtm) else {
            return false;
        };
        if index >= menu.numberOfItems() as usize {
            return false;
        }
        menu.performActionForItemAtIndex(index as isize);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_stale_all_tabs_menu_item_for_probe(
        &self,
        item_index: usize,
        close_index: usize,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some((menu, _)) = self.build_all_tabs_menu(mtm) else {
            return false;
        };
        if item_index >= menu.numberOfItems() as usize {
            return false;
        }
        let Some(window) = self.window() else {
            return false;
        };
        let Some(close_id) = crate::window_background::tab_id_at(&window, close_index) else {
            return false;
        };
        if !crate::window_background::close_tab(&window, close_id) {
            return false;
        }
        menu.performActionForItemAtIndex(item_index as isize);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_context_close_after_selection_for_probe(
        &self,
        target_index: usize,
        selected_index: usize,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(target_index).copied() else {
            return false;
        };
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(&menu, mtm, CLOSE_TAB, sel!(closeContextTab:), id);
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_background::select_tab(&window, selected_index) {
            return false;
        }
        menu.performActionForItemAtIndex(0);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_stale_context_close_for_probe(&self, target_index: usize) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(target_index).copied() else {
            return false;
        };
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(&menu, mtm, CLOSE_TAB, sel!(closeContextTab:), id);
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_background::close_tab(&window, id) {
            return false;
        }
        menu.performActionForItemAtIndex(0);
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn perform_context_close_others_after_selection_for_probe(
        &self,
        keep_index: usize,
        selected_index: usize,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(keep_index).copied() else {
            return false;
        };
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(
            &menu,
            mtm,
            CLOSE_OTHER_TABS,
            sel!(closeOtherContextTabs:),
            id,
        );
        let Some(window) = self.window() else {
            return false;
        };
        if !crate::window_background::select_tab(&window, selected_index) {
            return false;
        }
        menu.performActionForItemAtIndex(0);
        true
    }

    /// Synchronizes from the single-window controller only when its discrete generation
    /// changes. Window layout may call this freely without allocating labels in idle.
    pub(crate) fn controller_changed(&self, window: &NSWindow, controller: &TabController) {
        let generation = controller.generation();
        if self.ivars().model_generation.get() == generation {
            return;
        }
        let now = Instant::now();
        self.advance_structure_animations(now);
        self.advance_hover_animations(now);
        let structure_changed = self.ivars().tab_ids.borrow().as_slice() != controller.ids();
        if !structure_changed {
            let scroll_anchor = self.scroll_anchor();
            let labels_changed = controller.sync_labels(
                &mut self.ivars().labels.borrow_mut(),
                &mut self.ivars().changed_label_indices.borrow_mut(),
            );
            let selected = controller.selected_index();
            let selected_id = controller.selected_id();
            let initialized = self.ivars().model_generation.get() != u64::MAX;
            let selection_changed = initialized && self.ivars().selected_id.get() != selected_id;
            if selection_changed {
                let previous = self.ivars().selected_id.get().and_then(|id| {
                    controller
                        .ids()
                        .iter()
                        .position(|candidate| *candidate == id)
                });
                self.begin_selection_transition(previous, selected);
            } else if !initialized || self.ivars().selected.get() != selected {
                self.reset_selection_animation();
            }
            self.ivars().selected.set(selected);
            self.ivars().selected_id.set(selected_id);
            self.ivars().model_generation.set(generation);
            if labels_changed && !selection_changed && initialized {
                self.sync_changed_accessibility_labels();
            }
            self.rebuild_layout_geometry(window, selection_changed || !initialized, scroll_anchor);
            if selection_changed || !initialized {
                self.sync_accessibility_controls();
            }
            self.invalidate();
            return;
        }
        // A pointer gesture is expressed in indices from one exact controller generation.
        // If a shell exits, another close completes, or code reorders tabs while the mouse
        // is held, those indices can name different stable TabIds. Cancel before accepting
        // another drag event; our own mouse-up reorder has already taken the state, so it
        // cannot be mistaken for an external mutation here.
        if self.ivars().drag.take().is_some() {
            self.ivars().drag_mouse_down.borrow_mut().take();
            self.reset_drag_slides();
        }
        let old_ids = self.ivars().tab_ids.borrow().clone();
        let old_positions = {
            let layout = self.ivars().layout.borrow();
            let slides = self.ivars().structure_slides.borrow();
            layout
                .tabs()
                .iter()
                .enumerate()
                .map(|(index, tab)| tab.rect.x + slides.get(index).map_or(0.0, |slide| slide.value))
                .collect::<Vec<_>>()
        };
        let old_opacities = {
            let fades = self.ivars().structure_fades.borrow();
            (0..old_ids.len())
                .map(|index| fades.get(index).map_or(1.0, |fade| fade.value))
                .collect::<Vec<_>>()
        };
        let old_plus_x =
            self.ivars().layout.borrow().plus_rect().x + self.ivars().plus_slide.get().value;
        let new_ids = controller.ids().to_vec();
        let hovered_id = self
            .ivars()
            .hovered
            .get()
            .and_then(|index| old_ids.get(index).copied());
        let hovered =
            hovered_id.and_then(|id| new_ids.iter().position(|candidate| *candidate == id));
        if old_ids != new_ids {
            // Title-only generations are common and must not allocate animation storage.
            // Stable-ID remapping is needed only when the tab set or order really changes.
            let tab_hover_fades =
                remap_tab_fades(&old_ids, &new_ids, &self.ivars().tab_hover_fades.borrow());
            let cross_fades =
                remap_tab_fades(&old_ids, &new_ids, &self.ivars().cross_fades.borrow());
            *self.ivars().tab_hover_fades.borrow_mut() = tab_hover_fades;
            *self.ivars().cross_fades.borrow_mut() = cross_fades;
        }
        self.ivars().hovered.set(hovered);
        if hovered.is_none() {
            self.ivars().close_hovered.set(false);
            self.ivars().close_target_fade.set(Fade::OFF);
        }
        let selected = controller.selected_index();
        let selected_id = controller.selected_id();
        let initialized = self.ivars().model_generation.get() != u64::MAX;
        let selection_changed = initialized && self.ivars().selected_id.get() != selected_id;
        if selection_changed {
            let previous = self
                .ivars()
                .selected_id
                .get()
                .and_then(|id| new_ids.iter().position(|candidate| *candidate == id));
            self.begin_selection_transition(previous, selected);
        } else if !initialized || self.ivars().selected.get() != selected {
            // An unchanged stable ID can still move to a new index after reorder/removal.
            // That is geometry, not a selection change, so do not animate a false switch.
            self.reset_selection_animation();
        }
        let scroll_anchor = self.scroll_anchor();
        let _ = controller.sync_labels(
            &mut self.ivars().labels.borrow_mut(),
            &mut self.ivars().changed_label_indices.borrow_mut(),
        );
        self.remap_tab_inputs(&old_ids, &new_ids);
        *self.ivars().tab_ids.borrow_mut() = new_ids;
        self.ivars().selected.set(selected);
        self.ivars().selected_id.set(selected_id);
        self.ivars().model_generation.set(generation);
        self.rebuild_layout_geometry(window, selection_changed || !initialized, scroll_anchor);
        self.sync_accessibility_controls();
        let suppress = self
            .ivars()
            .suppress_next_structure_animation
            .replace(false);
        if initialized && !suppress && !self.ivars().reduce_motion.get() {
            self.begin_structure_transition(
                &old_ids,
                &old_positions,
                &old_opacities,
                old_plus_x,
                now,
            );
        } else {
            self.reset_structure_animation();
        }
        self.invalidate();
    }

    #[must_use]
    pub(crate) fn desired_height(window: &NSWindow) -> f64 {
        let scale = window.backingScaleFactor().max(1.0);
        (BAND_HEIGHT * crate::settings_ui::zoom() * scale).round() / scale
    }

    fn rebuild_layout(&self, window: &NSWindow) {
        self.rebuild_layout_geometry(window, true, None);
        // Window resize and zoom changes are direct manipulation, not tab-model edits.
        // Following them immediately avoids a lagging hit target under the pointer.
        self.reset_structure_animation();
    }

    fn scroll_anchor(&self) -> Option<(TabId, f64)> {
        let anchor = self.ivars().layout.borrow().scroll_anchor()?;
        let id = *self.ivars().tab_ids.borrow().get(anchor.index)?;
        Some((id, anchor.offset))
    }

    /// Keeps measured widths attached to stable identities across append/close/reorder.
    /// Structural operations are rare and may do a tiny O(T²) ID comparison; avoiding
    /// CoreText work for every survivor is materially cheaper at 20–50 tabs. Both vectors
    /// retain capacity, so repeated create/close bursts stop allocating after their peak.
    fn remap_tab_inputs(&self, old_ids: &[TabId], new_ids: &[TabId]) {
        let mut inputs = self.ivars().tab_inputs.borrow_mut();
        let mut scratch = self.ivars().tab_input_scratch.borrow_mut();
        let mut changed = self.ivars().changed_label_indices.borrow_mut();
        scratch.clear();
        scratch.reserve(new_ids.len());
        changed.clear();
        changed.reserve(new_ids.len());
        for (new_index, id) in new_ids.iter().copied().enumerate() {
            if let Some(old_index) = old_ids.iter().position(|candidate| *candidate == id)
                && let Some(input) = inputs.get(old_index).copied()
            {
                scratch.push(input);
            } else {
                scratch.push(TabInput::default());
                changed.push(new_index);
            }
        }
        std::mem::swap(&mut *inputs, &mut *scratch);

        let mut runs = self.ivars().title_runs.borrow_mut();
        let mut run_scratch = self.ivars().title_run_scratch.borrow_mut();
        run_scratch.clear();
        run_scratch.reserve(new_ids.len());
        for id in new_ids {
            let retained = old_ids
                .iter()
                .position(|candidate| candidate == id)
                .and_then(|old_index| runs.get_mut(old_index))
                .and_then(Option::take);
            run_scratch.push(retained);
        }
        std::mem::swap(&mut *runs, &mut *run_scratch);
    }

    fn rebuild_layout_geometry(
        &self,
        window: &NSWindow,
        reveal_selected: bool,
        scroll_anchor: Option<(TabId, f64)>,
    ) {
        let palette = self.ivars().palette.borrow();
        let zoom = crate::settings_ui::zoom();
        let labels = self.ivars().labels.borrow();
        let mut tabs = self.ivars().tab_inputs.borrow_mut();
        let mut title_runs = self.ivars().title_runs.borrow_mut();
        let zoom_changed = self.ivars().metrics_zoom.replace(zoom) != zoom;
        let metrics_dirty = self.ivars().label_metrics_dirty.replace(false)
            || zoom_changed
            || tabs.len() != labels.len()
            || title_runs.len() != labels.len();
        if zoom_changed {
            let tab_font = fonts::medium(13.0 / UI_BASE_SCALE);
            let plus_font = fonts::medium(17.0 / UI_BASE_SCALE);
            let overview_font = fonts::medium(16.0 / UI_BASE_SCALE);
            let settings_font = fonts::body(SETTINGS_GLYPH_SIZE / UI_BASE_SCALE);
            self.ivars()
                .plus_width
                .set(text_width("+", &plus_font, &palette.fg));
            self.ivars().overview_width.set(text_width(
                OVERVIEW_GLYPH,
                &overview_font,
                &palette.fg,
            ));
            self.ivars()
                .settings_width
                .set(text_width("⚙", &settings_font, &palette.fg));
            *self.ivars().tab_font.borrow_mut() = tab_font;
            *self.ivars().plus_font.borrow_mut() = plus_font;
            *self.ivars().overview_font.borrow_mut() = overview_font;
            *self.ivars().settings_font.borrow_mut() = settings_font;
            self.refresh_control_symbols();
        }
        if metrics_dirty {
            // CoreText measurement is much more expensive than retained rect arithmetic.
            // Recompute only after a label/zoom change, never for selection, scrolling,
            // animation, or each synchronous step of a live window resize.
            let font = self.ivars().tab_font.borrow();
            tabs.clear();
            tabs.reserve(labels.len());
            tabs.extend(labels.iter().map(|label| TabInput {
                label_width: self.measure_tab_label(label, &font, &palette.fg),
                subtitle_width: 0.0,
                has_dot: false,
                trailing_reserved_width: CLOSE_HIT_WIDTH * zoom,
            }));
            title_runs.clear();
            title_runs.reserve(labels.len());
            title_runs.extend(
                labels
                    .iter()
                    .map(|label| Some(self.build_title_run(label, &font))),
            );
            self.ivars().changed_label_indices.borrow_mut().clear();
        } else {
            let font = self.ivars().tab_font.borrow();
            for index in self.ivars().changed_label_indices.borrow_mut().drain(..) {
                let (Some(label), Some(tab)) = (labels.get(index), tabs.get_mut(index)) else {
                    continue;
                };
                tab.label_width = self.measure_tab_label(label, &font, &palette.fg);
                if let Some(run) = title_runs.get_mut(index) {
                    *run = Some(self.build_title_run(label, &font));
                }
                // A newly appended stable ID starts with a default metric record. Fill every
                // width-bearing field before layout so incremental append is identical to a
                // full rebuild and never lets the title consume the close affordance.
                tab.trailing_reserved_width = CLOSE_HIT_WIDTH * zoom;
            }
        }
        let mut layout = self.ivars().layout.borrow_mut();
        let scroll_offset = layout.scroll_offset();
        layout.rebuild(
            LayoutInput {
                window_width: self.bounds().size.width,
                ui_scale: zoom,
                backing_scale: window.backingScaleFactor(),
                leading_reserved_width: header_leading_reserved_width(
                    window.styleMask().contains(NSWindowStyleMask::FullScreen),
                ),
                trailing_reserved_width: SETTINGS_RESERVED_WIDTH * zoom,
            },
            tabs.as_slice(),
            scroll_offset,
        );
        if reveal_selected && let Some(selected) = self.ivars().selected.get() {
            let _ = layout.scroll_to_visible(selected);
        } else if let Some((id, offset)) = scroll_anchor
            && let Some(index) = self
                .ivars()
                .tab_ids
                .borrow()
                .iter()
                .position(|candidate| *candidate == id)
        {
            let _ = layout.restore_scroll_anchor(index, offset);
        }
        drop(layout);
        drop(tabs);
        drop(labels);
        drop(palette);
        self.sync_accessibility_frames();
    }

    fn measure_tab_label(
        &self,
        label: &str,
        font: &NSFont,
        colour: &objc2_app_kit::NSColor,
    ) -> f64 {
        #[cfg(debug_assertions)]
        self.ivars()
            .title_measurements
            .set(self.ivars().title_measurements.get().saturating_add(1));
        text_width(label, font, colour)
    }

    fn build_title_run(&self, label: &str, font: &NSFont) -> TabTitleRun {
        #[cfg(debug_assertions)]
        self.ivars()
            .title_run_builds
            .set(self.ivars().title_run_builds.get().saturating_add(1));
        TabTitleRun::new(label, font)
    }

    fn begin_structure_transition(
        &self,
        old_ids: &[TabId],
        old_positions: &[f64],
        old_opacities: &[f64],
        old_plus_x: f64,
        now: Instant,
    ) {
        let ivars = self.ivars();
        let layout = ivars.layout.borrow();
        let ids = ivars.tab_ids.borrow();
        let zoom = crate::settings_ui::zoom();
        let mut slides = ivars.structure_slides.borrow_mut();
        let mut fades = ivars.structure_fades.borrow_mut();
        slides.clear();
        fades.clear();
        slides.reserve(ids.len());
        fades.reserve(ids.len());
        for (index, id) in ids.iter().copied().enumerate() {
            let target_x = layout.tabs().get(index).map_or(0.0, |tab| tab.rect.x);
            if let Some((old_index, offset)) =
                survivor_transition(old_ids, old_positions, id, target_x)
            {
                let opacity = old_opacities.get(old_index).copied().unwrap_or(1.0);
                slides.push(Slide::from_offset(offset, now));
                fades.push(Fade::from_value(opacity, 1.0, now));
            } else {
                // New tabs materialize from the old plus-button edge and settle left by a
                // few points while fading in. Existing tabs never pay this opacity work.
                slides.push(Slide::from_offset(8.0 * zoom, now));
                fades.push(Fade::OFF.aim(1.0, now, STRUCTURE_SLIDE));
            }
        }
        let plus_offset = old_plus_x - layout.plus_rect().x;
        ivars.plus_slide.set(Slide::from_offset(plus_offset, now));
        drop(fades);
        drop(slides);
        drop(ids);
        drop(layout);
        self.arm_animation_timer();
    }

    fn advance_structure_animations(&self, now: Instant) {
        let ivars = self.ivars();
        for slide in ivars.structure_slides.borrow_mut().iter_mut() {
            *slide = slide.advance_over(now, STRUCTURE_SLIDE);
        }
        for fade in ivars.structure_fades.borrow_mut().iter_mut() {
            *fade = fade.advance(now, STRUCTURE_SLIDE);
        }
        ivars
            .plus_slide
            .set(ivars.plus_slide.get().advance_over(now, STRUCTURE_SLIDE));
    }

    fn reset_structure_animation(&self) {
        let ivars = self.ivars();
        ivars.structure_slides.borrow_mut().clear();
        ivars.structure_fades.borrow_mut().clear();
        ivars.plus_slide.set(Slide::REST);
        self.stop_animation_timer_if_idle();
    }

    fn structure_animation_active(&self) -> bool {
        let ivars = self.ivars();
        ivars.plus_slide.get().active()
            || ivars
                .structure_slides
                .borrow()
                .iter()
                .any(|slide| slide.active())
            || ivars
                .structure_fades
                .borrow()
                .iter()
                .any(|fade| fade.active())
    }

    fn rendered_tab_rect(&self, index: usize) -> Option<NSRect> {
        let ivars = self.ivars();
        let layout = ivars.layout.borrow();
        let rect = layout.tabs().get(index)?.rect;
        let offset = ivars
            .structure_slides
            .borrow()
            .get(index)
            .map_or(0.0, |slide| slide.value);
        Some(NSRect::new(
            NSPoint::new(rect.x + offset, rect.y),
            objc2_foundation::NSSize::new(rect.width, rect.height),
        ))
    }

    fn rendered_plus_rect(&self) -> NSRect {
        let ivars = self.ivars();
        let plus = ivars.layout.borrow().plus_rect();
        NSRect::new(
            NSPoint::new(plus.x + ivars.plus_slide.get().value, plus.y),
            objc2_foundation::NSSize::new(plus.width, plus.height),
        )
    }

    fn rendered_overview_rect(&self) -> NSRect {
        let ivars = self.ivars();
        let overview = ivars.layout.borrow().overview_rect();
        NSRect::new(
            NSPoint::new(overview.x + ivars.plus_slide.get().value, overview.y),
            objc2_foundation::NSSize::new(overview.width, overview.height),
        )
    }

    fn draw(&self) {
        #[cfg(debug_assertions)]
        self.ivars()
            .draw_calls
            .set(self.ivars().draw_calls.get().saturating_add(1));
        let palette = self.ivars().palette.borrow();
        let layout = self.ivars().layout.borrow();
        let tab_inputs = self.ivars().tab_inputs.borrow();
        let mut title_runs = self.ivars().title_runs.borrow_mut();
        palette.bg_up.setFill();
        NSBezierPath::fillRect(self.bounds());

        let zoom = crate::settings_ui::zoom();
        let font = self.ivars().tab_font.borrow();
        let dragged_source = self
            .ivars()
            .drag
            .get()
            .filter(|drag| drag.active)
            .map(|drag| drag.source);
        let drag_slides = self.ivars().drag_slides.borrow();
        let structure_slides = self.ivars().structure_slides.borrow();
        let structure_fades = self.ivars().structure_fades.borrow();
        let tab_hover_fades = self.ivars().tab_hover_fades.borrow();
        let cross_fades = self.ivars().cross_fades.borrow();
        let Some(graphics) = NSGraphicsContext::currentContext() else {
            return;
        };
        let context = graphics.CGContext();
        graphics.saveGraphicsState();
        let strip = layout.strip_rect();
        NSBezierPath::clipRect(NSRect::new(
            NSPoint::new(strip.x, strip.y),
            objc2_foundation::NSSize::new(strip.width, strip.height),
        ));
        for (index, geometry) in layout.tabs().iter().enumerate() {
            if dragged_source == Some(index) {
                continue;
            }
            let drag_slide = if dragged_source.is_some() {
                drag_slides.get(index).map_or(0.0, |slide| slide.value)
            } else {
                0.0
            };
            let structure_slide = structure_slides.get(index).map_or(0.0, |slide| slide.value);
            let tab_opacity = structure_fades.get(index).map_or(1.0, |fade| fade.value);
            let rect = NSRect::new(
                NSPoint::new(
                    geometry.rect.x + structure_slide + drag_slide,
                    geometry.rect.y,
                ),
                objc2_foundation::NSSize::new(geometry.rect.width, geometry.rect.height),
            );
            if rect.origin.x + rect.size.width <= layout.strip_rect().x
                || rect.origin.x >= layout.strip_rect().right()
            {
                continue;
            }
            let selection_alpha = self.selection_alpha(index);
            let tab_hover_alpha = tab_hover_fades.get(index).map_or(0.0, |fade| fade.value);
            let cross_alpha = cross_fades.get(index).map_or(0.0, |fade| fade.value);
            let fill = if selection_alpha >= 1.0 && tab_hover_alpha <= 0.0 {
                palette.tab_selected.clone()
            } else if selection_alpha <= 0.0 && tab_hover_alpha <= 0.0 {
                palette.bg1.clone()
            } else {
                let base = Palette::mix(&palette.bg1, &palette.tab_hover, tab_hover_alpha);
                let selected = Palette::mix(
                    &palette.tab_selected,
                    &palette.control_hover,
                    tab_hover_alpha,
                );
                Palette::mix(&base, &selected, selection_alpha)
            };
            if tab_opacity >= 1.0 {
                fill.setFill();
            } else {
                Palette::wash(&fill, tab_opacity).setFill();
            }
            fill_tab_shape(&context, rect, TAB_RADIUS * zoom);
            if selection_alpha > 0.0 {
                if selection_alpha >= 1.0 && tab_opacity >= 1.0 {
                    palette.accent.setFill();
                } else {
                    Palette::wash(&palette.accent, selection_alpha * tab_opacity).setFill();
                }
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(rect.origin.x, rect.origin.y + rect.size.height - 2.0 * zoom),
                    objc2_foundation::NSSize::new(rect.size.width, 2.0 * zoom),
                ));
            }
            let ink = if tab_opacity >= 1.0 && selection_alpha <= 0.0 {
                palette.tab_text.clone()
            } else if tab_opacity >= 1.0 && selection_alpha >= 1.0 {
                palette.fg.clone()
            } else {
                palette.tier((0.55 + 0.45 * selection_alpha) * tab_opacity)
            };
            let measured_width = tab_inputs.get(index).map_or(0.0, |input| input.label_width);
            if let Some(run) = title_runs.get_mut(index).and_then(Option::as_mut) {
                draw_tab_title(
                    run,
                    measured_width,
                    rect,
                    CLOSE_HIT_WIDTH * zoom,
                    &font,
                    &ink,
                );
            }
            if cross_alpha > 0.0 && tab_opacity > 0.0 {
                let close = close_rect(rect, zoom);
                let close_target_alpha = if self.ivars().hovered.get() == Some(index) {
                    self.ivars().close_target_fade.get().value
                } else {
                    0.0
                };
                // Selected tabs start brighter, but every cross still has visible room
                // to brighten when the pointer enters its exact close target.
                let baseline = 0.72 + 0.14 * selection_alpha;
                let brightness = baseline + (1.0 - baseline) * close_target_alpha;
                let close_ink = palette.tier(brightness * cross_alpha * tab_opacity);
                let centre = NSPoint::new(
                    close.origin.x + close.size.width / 2.0,
                    close.origin.y + close.size.height / 2.0,
                );
                let half = 3.5 * zoom;
                close_ink.setStroke();
                CGContext::set_line_width(Some(&context), 1.5 * zoom);
                CGContext::set_line_cap(Some(&context), CGLineCap::Round);
                CGContext::begin_path(Some(&context));
                CGContext::move_to_point(Some(&context), centre.x - half, centre.y - half);
                CGContext::add_line_to_point(Some(&context), centre.x + half, centre.y + half);
                CGContext::move_to_point(Some(&context), centre.x + half, centre.y - half);
                CGContext::add_line_to_point(Some(&context), centre.x - half, centre.y + half);
                CGContext::stroke_path(Some(&context));
            }
        }

        if let Some(drag) = self.ivars().drag.get()
            && drag.active
            && let Some(source) = layout.tabs().get(drag.source)
        {
            let strip = layout.strip_rect();
            let max_x = (strip.right() - source.rect.width).max(strip.x);
            let ghost_x = (drag.current.x - drag.grab_offset_x).clamp(strip.x, max_x);
            let ghost = NSRect::new(
                NSPoint::new(ghost_x, source.rect.y - 2.0 * zoom),
                objc2_foundation::NSSize::new(source.rect.width, source.rect.height),
            );
            palette.tab_selected.setFill();
            fill_tab_shape(&context, ghost, TAB_RADIUS * zoom);
            palette.accent.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(
                    ghost.origin.x,
                    ghost.origin.y + ghost.size.height - 2.0 * zoom,
                ),
                objc2_foundation::NSSize::new(ghost.size.width, 2.0 * zoom),
            ));
            if let Some(run) = title_runs.get_mut(drag.source).and_then(Option::as_mut) {
                draw_tab_title(
                    run,
                    tab_inputs
                        .get(drag.source)
                        .map_or(0.0, |input| input.label_width),
                    ghost,
                    0.0,
                    &font,
                    &palette.fg,
                );
            }
        }
        graphics.restoreGraphicsState();

        // Bidirectional fades advertise exactly the directions that still contain tabs.
        // Six ordinary fills run only while AppKit repaints; there is no layer, bitmap,
        // timer, or idle GPU work attached to overflow.
        let fade = layout.left_fade();
        if fade.width > 0.0 {
            const STEPS: usize = 6;
            for step in 0..STEPS {
                let x0 = fade.x + fade.width * step as f64 / STEPS as f64;
                let x1 = fade.x + fade.width * (step + 1) as f64 / STEPS as f64;
                palette.tab_overflow_fades[STEPS - step - 1].setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(x0, fade.y),
                    objc2_foundation::NSSize::new(x1 - x0, fade.height),
                ));
            }
        }

        // Conceal a partially visible trailing title before it reaches the pinned plus.
        // Six ordinary fills run only while AppKit repaints; there is no layer, bitmap,
        // timer, or idle GPU work attached to overflow.
        let fade = layout.right_fade();
        if fade.width > 0.0 {
            const STEPS: usize = 6;
            for step in 0..STEPS {
                let x0 = fade.x + fade.width * step as f64 / STEPS as f64;
                let x1 = fade.x + fade.width * (step + 1) as f64 / STEPS as f64;
                palette.tab_overflow_fades[step].setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(x0, fade.y),
                    objc2_foundation::NSSize::new(x1 - x0, fade.height),
                ));
            }
        }

        let plus_layout = layout.plus_rect();
        let plus = mt_gpu::tab_layout::Rect {
            x: plus_layout.x + self.ivars().plus_slide.get().value,
            ..plus_layout
        };
        let plus_alpha = self.ivars().plus_hover_fade.get().value;
        let plus_pressed = self.ivars().pressed_control.get() == Some(ControlKind::Plus);
        if plus_alpha > 0.0 || plus_pressed {
            control_fill(&palette, plus_alpha, plus_pressed).setFill();
            fill_control_shape(&context, plus, zoom);
        }
        self.draw_control_symbol(
            &self.ivars().plus_images,
            plus,
            PLUS_SYMBOL_SIZE * zoom,
            plus_alpha,
            "+",
            &self.ivars().plus_font,
            self.ivars().plus_width.get(),
            &palette.tab_text,
            &palette.fg,
        );
        if layout.has_overflow() {
            let overview_layout = layout.overview_rect();
            let overview = mt_gpu::tab_layout::Rect {
                x: overview_layout.x + self.ivars().plus_slide.get().value,
                ..overview_layout
            };
            let overview_alpha = self
                .ivars()
                .overview_hover_fade
                .get()
                .value
                .max(f64::from(self.ivars().overview_menu_open.get()));
            let overview_pressed =
                self.ivars().pressed_control.get() == Some(ControlKind::Overview);
            if overview_alpha > 0.0 || overview_pressed {
                control_fill(&palette, overview_alpha, overview_pressed).setFill();
                fill_control_shape(&context, overview, zoom);
            }
            self.draw_control_symbol(
                &self.ivars().overview_images,
                overview,
                OVERVIEW_SYMBOL_SIZE * zoom,
                overview_alpha,
                OVERVIEW_GLYPH,
                &self.ivars().overview_font,
                self.ivars().overview_width.get(),
                &palette.tab_text,
                &palette.fg,
            );
        }
        let settings = settings_hit_rect(self.bounds(), zoom);
        let settings_alpha = self.ivars().settings_hover_fade.get().value;
        let settings_pressed = self.ivars().pressed_control.get() == Some(ControlKind::Settings);
        if settings_alpha > 0.0 || settings_pressed {
            control_fill(&palette, settings_alpha, settings_pressed).setFill();
            fill_control_shape(
                &context,
                mt_gpu::tab_layout::Rect {
                    x: settings.origin.x,
                    y: settings.origin.y,
                    width: settings.size.width,
                    height: settings.size.height,
                },
                zoom,
            );
        }
        self.draw_control_symbol(
            &self.ivars().settings_images,
            mt_gpu::tab_layout::Rect {
                x: settings.origin.x,
                y: settings.origin.y,
                width: settings.size.width,
                height: settings.size.height,
            },
            SETTINGS_SYMBOL_SIZE * zoom,
            settings_alpha,
            "⚙",
            &self.ivars().settings_font,
            self.ivars().settings_width.get(),
            &palette.settings_text,
            &palette.settings_hover_text,
        );
        if crate::updater::update_available() {
            let badge_size = 6.0 * zoom;
            let badge = NSRect::new(
                NSPoint::new(
                    settings.origin.x + settings.size.width - badge_size * 0.8,
                    (settings.origin.y - badge_size * 0.1).max(0.0),
                ),
                objc2_foundation::NSSize::new(badge_size, badge_size),
            );
            crate::settings_ui::palette::swatch_colour(mt_core::UPDATE_BADGE).setFill();
            NSBezierPath::bezierPathWithOvalInRect(badge).fill();
        }
        palette.line.setFill();
        NSBezierPath::fillRect(NSRect::new(
            NSPoint::new(0.0, layout.hairline_y()),
            objc2_foundation::NSSize::new(self.bounds().size.width, 1.0 / window_scale(self)),
        ));
    }

    fn hit(&self, event: &NSEvent) -> TabHit {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        if NSPointInRect(point, self.rendered_plus_rect()) {
            return TabHit::Plus;
        }
        if NSPointInRect(point, self.rendered_overview_rect()) {
            return TabHit::Overview;
        }
        let (count, strip) = {
            let layout = self.ivars().layout.borrow();
            (layout.tabs().len(), layout.strip_rect())
        };
        for index in 0..count {
            if self
                .rendered_tab_rect(index)
                .is_some_and(|rect| NSPointInRect(point, rect))
                && strip.contains(point.x, point.y)
            {
                return TabHit::Tab(index);
            }
        }
        if NSPointInRect(point, self.bounds()) {
            // AppKit's automatic full-size-titlebar dragging is disabled for this view.
            // Every header point not owned by a tab, plus, or Settings therefore becomes
            // our explicit window-drag surface, including the narrow band above tabs.
            TabHit::DragRegion
        } else {
            TabHit::None
        }
    }

    fn mouse_down_inner(&self, event: &NSEvent) {
        self.ivars().drag_mouse_down.borrow_mut().take();
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        if NSPointInRect(
            point,
            settings_hit_rect(self.bounds(), crate::settings_ui::zoom()),
        ) {
            self.ivars().drag.set(None);
            self.with_pressed_control(ControlKind::Settings, || {
                if let Some(mtm) = MainThreadMarker::new() {
                    crate::settings_window::open_or_focus(mtm);
                }
            });
            return;
        }
        match self.hit(event) {
            TabHit::Tab(index) => {
                if self.ivars().hovered.get() == Some(index)
                    && self
                        .close_rect_at(index)
                        .is_some_and(|rect| NSPointInRect(point, rect))
                {
                    self.ivars().drag.set(None);
                    if let Some(window) = self.window() {
                        crate::close::request_tab_at(&window, index);
                    }
                    return;
                }
                self.select_tab(index);
                let grab_offset_x = self
                    .rendered_tab_rect(index)
                    .map_or(0.0, |tab| point.x - tab.origin.x);
                self.ivars().drag.set(Some(DragState {
                    source: index,
                    origin: point,
                    current: point,
                    grab_offset_x,
                    target: index,
                    active: false,
                }));
                *self.ivars().drag_mouse_down.borrow_mut() = Some(event.retain());
            }
            TabHit::Plus => {
                self.ivars().drag.set(None);
                self.with_pressed_control(ControlKind::Plus, || {
                    if let Some(window) = self.window() {
                        crate::app::open_tab(&window);
                    }
                });
            }
            TabHit::Overview => {
                self.ivars().drag.set(None);
                self.with_pressed_control(ControlKind::Overview, || {
                    self.show_all_tabs();
                });
            }
            TabHit::DragRegion => {
                self.ivars().drag.set(None);
                if let Some(window) = self.window() {
                    if event.clickCount() >= 2 {
                        perform_titlebar_double_click(&window);
                    } else {
                        window.performWindowDragWithEvent(event);
                    }
                }
            }
            TabHit::None => self.ivars().drag.set(None),
        }
    }

    fn mouse_dragged_inner(&self, event: &NSEvent) {
        let Some(mut drag) = self.ivars().drag.get() else {
            return;
        };
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        if !drag.active {
            let dx = point.x - drag.origin.x;
            let dy = point.y - drag.origin.y;
            if dx * dx + dy * dy <= 16.0 {
                return;
            }
            drag.active = true;
            self.reset_hover_animation();
            self.prepare_drag_slides();
        }
        let previous_x = drag.current.x;
        drag.current = point;
        let strip = self.ivars().layout.borrow().strip_rect();
        if should_detach_tab(
            point,
            strip,
            DETACH_VERTICAL_DISTANCE * crate::settings_ui::zoom(),
        ) {
            let mouse_down = self.ivars().drag_mouse_down.borrow_mut().take();
            self.ivars().drag.set(None);
            self.reset_drag_slides();
            self.reset_hover_animation();
            if let Some(mouse_down) = mouse_down {
                self.detach_into_window(&mouse_down, drag.source);
            }
            self.invalidate();
            return;
        }
        let edge_delta = self.drag_edge_scroll_step(point.x, Instant::now());
        if edge_delta != 0.0 {
            self.sync_accessibility_frames();
        }
        let next_target = {
            let layout = self.ivars().layout.borrow();
            let Some(source) = layout.tabs().get(drag.source) else {
                self.ivars().drag.set(None);
                return;
            };
            let strip = layout.strip_rect();
            let ghost_left = (point.x - drag.grab_offset_x)
                .clamp(strip.x, (strip.right() - source.rect.width).max(strip.x));
            let ghost_right = ghost_left + source.rect.width;
            drag_target_at(
                drag.source,
                drag.target,
                point.x - previous_x + edge_delta,
                ghost_left,
                ghost_right,
                layout.tabs(),
            )
        };
        if next_target != drag.target {
            drag.target = next_target;
            self.aim_drag_slides(drag.source, drag.target);
        }
        self.ivars().drag.set(Some(drag));
        self.arm_animation_timer();
        self.invalidate();
    }

    fn detach_into_window(&self, mouse_down: &NSEvent, source: usize) {
        let Some(window) = self.window() else {
            return;
        };
        let destination = if crate::window_background::tab_count(&window) > 1 {
            crate::app::detach_tab_to_new_window(&window, source)
        } else {
            Some(window)
        };
        let Some(destination) = destination else {
            return;
        };
        // AppKit requires the original left-mouse-down that initiated this physical
        // gesture. The destination starts exactly over the source window, so the retained
        // event preserves both the documented ownership contract and the grab offset.
        destination.performWindowDragWithEvent(mouse_down);
    }

    fn mouse_up_inner(&self, event: &NSEvent) {
        self.ivars().drag_mouse_down.borrow_mut().take();
        let Some(drag) = self.ivars().drag.take() else {
            return;
        };
        self.reset_drag_edge_scroll();
        if drag.active
            && let Some(window) = self.window()
        {
            self.finish_drag_slides();
            let insertion = if drag.target > drag.source {
                drag.target + 1
            } else {
                drag.target
            };
            self.ivars().suppress_next_structure_animation.set(true);
            if !crate::window_background::reorder_tab(&window, drag.source, insertion) {
                self.ivars().suppress_next_structure_animation.set(false);
            }
        }
        self.reset_drag_slides();
        self.update_hover(event);
        self.invalidate();
    }

    fn scroll_wheel_inner(&self, event: &NSEvent) {
        let delta = tab_scroll_delta(
            event.scrollingDeltaX(),
            event.scrollingDeltaY(),
            event.modifierFlags().contains(NSEventModifierFlags::Shift),
            event.hasPreciseScrollingDeltas(),
        );
        if delta == 0.0 {
            return;
        }
        let changed = {
            let mut layout = self.ivars().layout.borrow_mut();
            let target = layout.scroll_offset() + delta;
            layout.set_scroll_offset(target)
        };
        if changed {
            // Geometry under the stationary pointer changed; recompute ownership so a
            // cross never remains attached to the tab that just scrolled away.
            self.reset_structure_animation();
            self.update_hover(event);
            self.sync_accessibility_frames();
            self.invalidate();
        }
    }

    fn prepare_drag_slides(&self) {
        let count = self.ivars().layout.borrow().tabs().len();
        let mut slides = self.ivars().drag_slides.borrow_mut();
        slides.clear();
        slides.resize(count, Slide::REST);
    }

    fn aim_drag_slides(&self, source: usize, target: usize) {
        let layout = self.ivars().layout.borrow();
        let Some(source_tab) = layout.tabs().get(source) else {
            return;
        };
        let displacement = source_tab.rect.width + TAB_GAP * crate::settings_ui::zoom();
        let now = Instant::now();
        let mut slides = self.ivars().drag_slides.borrow_mut();
        for (index, slide) in slides.iter_mut().enumerate() {
            let target_offset = if target < source && (target..source).contains(&index) {
                displacement
            } else if target > source && (source + 1..=target).contains(&index) {
                -displacement
            } else {
                0.0
            };
            if self.ivars().reduce_motion.get() {
                *slide = Slide {
                    value: target_offset,
                    from: target_offset,
                    target: target_offset,
                    started: None,
                };
            } else {
                *slide = slide.aim(target_offset, now);
            }
        }
        drop(slides);
        drop(layout);
        self.arm_animation_timer();
    }

    fn finish_drag_slides(&self) {
        for slide in self.ivars().drag_slides.borrow_mut().iter_mut() {
            slide.value = slide.target;
            slide.from = slide.target;
            slide.started = None;
        }
    }

    fn reset_drag_slides(&self) {
        self.ivars().drag_slides.borrow_mut().clear();
        self.reset_drag_edge_scroll();
        self.stop_animation_timer_if_idle();
    }

    fn right_mouse_down_inner(&self, event: &NSEvent) {
        let TabHit::Tab(index) = self.hit(event) else {
            return;
        };
        let Some(id) = self.ivars().tab_ids.borrow().get(index).copied() else {
            return;
        };
        let Some(target) = self.window() else {
            return;
        };
        let _ = crate::window_background::select_tab_id(&target, id);
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let menu = NSMenu::new(mtm);
        self.add_tab_menu_item(
            &menu,
            mtm,
            crate::tabmenu::RENAME_TITLE,
            sel!(renameContextTab:),
            id,
        );
        self.add_tab_menu_item(&menu, mtm, COPY_TAB_LINK, sel!(copyContextTabLink:), id);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        self.add_tab_menu_item(&menu, mtm, CLOSE_TAB, sel!(closeContextTab:), id);
        self.add_tab_menu_item(
            &menu,
            mtm,
            CLOSE_OTHER_TABS,
            sel!(closeOtherContextTabs:),
            id,
        );
        NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
    }

    /// Opens a short-lived native menu containing the full, untruncated label of every
    /// tab. AppKit supplies scrolling, arrows, Return/Escape and type-to-select even for
    /// 50+ rows; no panel, timer, renderer, or cached duplicate list survives dismissal.
    pub(crate) fn show_all_tabs(&self) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some((menu, selected_item)) = self.build_all_tabs_menu(mtm) else {
            return false;
        };
        // Drop every RefCell borrow before AppKit enters modal menu tracking: a PTY can
        // close or rename a tab while the menu is open. Items carry stable TabIds, so a
        // vanished row becomes a safe no-op instead of selecting its replacement index.
        let anchor = {
            let layout = self.ivars().layout.borrow();
            let rect = if layout.has_overflow() {
                layout.overview_rect()
            } else {
                layout.plus_rect()
            };
            NSPoint::new(rect.x + rect.width / 2.0, rect.bottom())
        };
        let positioning = selected_item
            .as_deref()
            .map_or(std::ptr::null(), |item| item as *const NSMenuItem);
        self.ivars().overview_menu_open.set(true);
        self.invalidate();
        self.displayIfNeeded();
        let shown: bool = unsafe {
            msg_send![
                &*menu,
                popUpMenuPositioningItem: positioning,
                atLocation: anchor,
                inView: self
            ]
        };
        self.ivars().overview_menu_open.set(false);
        self.invalidate();
        shown
    }

    pub(crate) fn reveal_selected(&self) -> bool {
        let Some(selected) = self.ivars().selected.get() else {
            return false;
        };
        let changed = self.ivars().layout.borrow_mut().scroll_to_visible(selected);
        if changed {
            self.sync_accessibility_frames();
            self.invalidate();
        }
        changed
    }

    fn build_all_tabs_menu(
        &self,
        mtm: MainThreadMarker,
    ) -> Option<(Retained<NSMenu>, Option<Retained<NSMenuItem>>)> {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("All Tabs"));
        let selected_id = self.ivars().selected_id.get();
        let mut selected_item = None;
        {
            let labels = self.ivars().labels.borrow();
            let ids = self.ivars().tab_ids.borrow();
            if labels.is_empty() || labels.len() != ids.len() {
                return None;
            }
            for (index, (id, label)) in ids.iter().copied().zip(labels.iter()).enumerate() {
                let Ok(tag) = isize::try_from(id.raw()) else {
                    continue;
                };
                let title = if label.is_empty() {
                    "Untitled Terminal Tab"
                } else {
                    label
                };
                let key = if index < 8 {
                    char::from_digit((index + 1) as u32, 10)
                        .map(|value| value.to_string())
                        .unwrap_or_default()
                } else if index + 1 == labels.len() {
                    String::from("9")
                } else {
                    String::new()
                };
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(title),
                        Some(sel!(selectListedTab:)),
                        &NSString::from_str(&key),
                    )
                };
                item.setTag(tag);
                unsafe { item.setTarget(Some(self.as_ref())) };
                if selected_id == Some(id) {
                    item.setState(NSControlStateValueOn);
                    selected_item = Some(item.clone());
                }
                menu.addItem(&item);
            }
        }
        Some((menu, selected_item))
    }

    fn add_tab_menu_item(
        &self,
        menu: &NSMenu,
        mtm: MainThreadMarker,
        title: &str,
        action: objc2::runtime::Sel,
        id: TabId,
    ) {
        let Ok(tag) = isize::try_from(id.raw()) else {
            return;
        };
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(""),
            )
        };
        item.setTag(tag);
        unsafe { item.setTarget(Some(self.as_ref())) };
        menu.addItem(&item);
    }

    fn select_tab(&self, index: usize) {
        if let Some(window) = self.window() {
            let _ = crate::window_background::select_tab(&window, index);
        }
    }

    fn update_hover(&self, event: &NSEvent) {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let settings_hovered = NSPointInRect(
            point,
            settings_hit_rect(self.bounds(), crate::settings_ui::zoom()),
        );
        let hit = if settings_hovered {
            TabHit::None
        } else {
            self.hit(event)
        };
        let hovered = match hit {
            TabHit::Tab(index) => Some(index),
            _ => None,
        };
        let plus_hovered = hit == TabHit::Plus;
        let overview_hovered = hit == TabHit::Overview;
        let close_hovered = hovered
            .and_then(|index| self.close_rect_at(index))
            .is_some_and(|rect| NSPointInRect(point, rect));
        let previous_hovered = self.ivars().hovered.replace(hovered);
        let previous_close_hovered = self.ivars().close_hovered.replace(close_hovered);
        let previous_plus_hovered = self.ivars().plus_hovered.replace(plus_hovered);
        let previous_overview_hovered = self.ivars().overview_hovered.replace(overview_hovered);
        let previous_settings_hovered = self.ivars().settings_hovered.replace(settings_hovered);
        let changed = previous_hovered != hovered
            || previous_close_hovered != close_hovered
            || previous_plus_hovered != plus_hovered
            || previous_overview_hovered != overview_hovered
            || previous_settings_hovered != settings_hovered;
        if changed {
            self.aim_hover_fades(previous_hovered, hovered, close_hovered);
            let now = Instant::now();
            let duration = if self.ivars().reduce_motion.get() {
                Duration::ZERO
            } else {
                TAB_HOVER_FADE
            };
            self.ivars()
                .plus_hover_fade
                .set(self.ivars().plus_hover_fade.get().aim(
                    if plus_hovered { 1.0 } else { 0.0 },
                    now,
                    duration,
                ));
            self.ivars()
                .overview_hover_fade
                .set(self.ivars().overview_hover_fade.get().aim(
                    if overview_hovered { 1.0 } else { 0.0 },
                    now,
                    duration,
                ));
            self.ivars()
                .settings_hover_fade
                .set(self.ivars().settings_hover_fade.get().aim(
                    if settings_hovered { 1.0 } else { 0.0 },
                    now,
                    duration,
                ));
            self.arm_animation_timer();
            self.invalidate();
        }
    }

    fn clear_hover(&self) {
        let previous_hovered = self.ivars().hovered.take();
        let tab_changed = previous_hovered.is_some();
        let close_changed = self.ivars().close_hovered.replace(false);
        let plus_changed = self.ivars().plus_hovered.replace(false);
        let overview_changed = self.ivars().overview_hovered.replace(false);
        let settings_changed = self.ivars().settings_hovered.replace(false);
        if tab_changed || close_changed || plus_changed || overview_changed || settings_changed {
            self.aim_hover_fades(previous_hovered, None, false);
            let now = Instant::now();
            let duration = if self.ivars().reduce_motion.get() {
                Duration::ZERO
            } else {
                TAB_HOVER_FADE
            };
            self.ivars()
                .plus_hover_fade
                .set(self.ivars().plus_hover_fade.get().aim(0.0, now, duration));
            self.ivars().overview_hover_fade.set(
                self.ivars()
                    .overview_hover_fade
                    .get()
                    .aim(0.0, now, duration),
            );
            self.ivars().settings_hover_fade.set(
                self.ivars()
                    .settings_hover_fade
                    .get()
                    .aim(0.0, now, duration),
            );
            self.arm_animation_timer();
            self.invalidate();
        }
    }

    fn aim_hover_fades(
        &self,
        previous_hovered: Option<usize>,
        hovered: Option<usize>,
        close_hovered: bool,
    ) {
        let ivars = self.ivars();
        let now = Instant::now();
        let tab_duration = if ivars.reduce_motion.get() {
            Duration::ZERO
        } else {
            TAB_HOVER_FADE
        };
        let close_duration = if ivars.reduce_motion.get() {
            Duration::ZERO
        } else {
            CLOSE_FADE
        };
        if hovered != previous_hovered {
            // Close-target emphasis belongs to one tab. Carrying its opacity across a
            // tab boundary makes the new cross appear hovered first and then dim even
            // though the pointer never entered its close target.
            ivars.close_target_fade.set(close_fade_after_tab_change(
                previous_hovered,
                hovered,
                ivars.close_target_fade.get(),
            ));
            // Each stable tab owns its own opacity. On a direct tab-to-tab move the
            // outgoing tab can therefore fade out while the incoming one fades in,
            // instead of a single visual slot changing owners in one frame.
            aim_tab_fades(
                &mut ivars.tab_hover_fades.borrow_mut(),
                hovered,
                now,
                tab_duration,
            );
            aim_tab_fades(
                &mut ivars.cross_fades.borrow_mut(),
                hovered,
                now,
                close_duration,
            );
        }
        ivars
            .close_target_fade
            .set(ivars.close_target_fade.get().aim(
                if close_hovered { 1.0 } else { 0.0 },
                now,
                close_duration,
            ));
        self.arm_animation_timer();
    }

    fn begin_selection_transition(&self, from: Option<usize>, to: Option<usize>) {
        if self.ivars().reduce_motion.get() {
            self.reset_selection_animation();
            return;
        }
        let Some(to) = to else {
            self.reset_selection_animation();
            return;
        };
        let ivars = self.ivars();
        let now = Instant::now();
        ivars
            .selection_fade
            .set(ivars.selection_fade.get().advance(now, SELECTION_FADE));
        let fallback = ivars.selected.get();
        let from_start = from
            .map(|index| self.selection_alpha_with_fallback(index, fallback))
            .unwrap_or(0.0);
        // If the previously selected stable ID was removed, an equal numeric index now
        // names a different tab. It must fade in from inactive rather than inheriting the
        // removed tab's selected opacity merely because it occupied the same slot.
        let to_start = if from.is_none() {
            0.0
        } else {
            self.selection_alpha_with_fallback(to, fallback)
        };
        ivars.selection_from.set(from);
        ivars.selection_to.set(Some(to));
        ivars.selection_from_start.set(from_start);
        ivars.selection_to_start.set(to_start);
        ivars
            .selection_fade
            .set(Fade::OFF.aim(1.0, now, SELECTION_FADE));
        self.arm_animation_timer();
    }

    fn selection_alpha(&self, index: usize) -> f64 {
        self.selection_alpha_with_fallback(index, self.ivars().selected.get())
    }

    fn selection_alpha_with_fallback(&self, index: usize, fallback: Option<usize>) -> f64 {
        let ivars = self.ivars();
        let progress = ivars.selection_fade.get().value;
        if ivars.selection_from.get() == Some(index) {
            return ivars.selection_from_start.get() * (1.0 - progress);
        }
        if ivars.selection_to.get() == Some(index) {
            let start = ivars.selection_to_start.get();
            return start + (1.0 - start) * progress;
        }
        if fallback == Some(index) { 1.0 } else { 0.0 }
    }

    fn reset_selection_animation(&self) {
        let ivars = self.ivars();
        ivars.selection_from.set(None);
        ivars.selection_to.set(None);
        ivars.selection_from_start.set(0.0);
        ivars.selection_to_start.set(0.0);
        ivars.selection_fade.set(Fade::OFF);
    }

    fn arm_animation_timer(&self) {
        let ivars = self.ivars();
        let active = self.hover_animation_active()
            || ivars.close_target_fade.get().active()
            || ivars.plus_hover_fade.get().active()
            || ivars.overview_hover_fade.get().active()
            || ivars.settings_hover_fade.get().active()
            || ivars.selection_fade.get().active()
            || self.structure_animation_active()
            || self.drag_autoscroll_active()
            || ivars
                .drag_slides
                .borrow()
                .iter()
                .any(|slide| slide.active());
        if !active || ivars.animation_timer.borrow().is_some() {
            return;
        }
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                HOVER_FRAME_INTERVAL,
                self,
                sel!(tickInteractionAnimation),
                None,
                true,
            )
        };
        // Common modes keep the short transition smooth while AppKit is tracking a
        // pointer gesture; the timer is still invalidated as soon as all fades finish.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        *ivars.animation_timer.borrow_mut() = Some(timer);
    }

    fn advance_interaction_animations(&self) {
        let ivars = self.ivars();
        let now = Instant::now();
        self.advance_hover_animations(now);
        ivars
            .close_target_fade
            .set(ivars.close_target_fade.get().advance(now, CLOSE_FADE));
        ivars
            .selection_fade
            .set(ivars.selection_fade.get().advance(now, SELECTION_FADE));
        ivars
            .plus_hover_fade
            .set(ivars.plus_hover_fade.get().advance(now, TAB_HOVER_FADE));
        ivars
            .overview_hover_fade
            .set(ivars.overview_hover_fade.get().advance(now, TAB_HOVER_FADE));
        ivars
            .settings_hover_fade
            .set(ivars.settings_hover_fade.get().advance(now, TAB_HOVER_FADE));
        self.advance_structure_animations(now);
        self.advance_drag_autoscroll();
        for slide in ivars.drag_slides.borrow_mut().iter_mut() {
            *slide = slide.advance(now);
        }
        let active = self.hover_animation_active()
            || ivars.close_target_fade.get().active()
            || ivars.plus_hover_fade.get().active()
            || ivars.overview_hover_fade.get().active()
            || ivars.settings_hover_fade.get().active()
            || ivars.selection_fade.get().active()
            || self.structure_animation_active()
            || self.drag_autoscroll_active()
            || ivars
                .drag_slides
                .borrow()
                .iter()
                .any(|slide| slide.active());
        if !active {
            if !ivars.selection_fade.get().active() {
                ivars.selection_from.set(None);
                ivars.selection_to.set(None);
            }
            if let Some(timer) = ivars.animation_timer.borrow_mut().take() {
                timer.invalidate();
            }
        }
        self.invalidate();
    }

    fn reset_hover_animation(&self) {
        let ivars = self.ivars();
        ivars.hovered.set(None);
        ivars.close_hovered.set(false);
        ivars.plus_hovered.set(false);
        ivars.overview_hovered.set(false);
        ivars.settings_hovered.set(false);
        ivars.tab_hover_fades.borrow_mut().fill(Fade::OFF);
        ivars.cross_fades.borrow_mut().fill(Fade::OFF);
        ivars.close_target_fade.set(Fade::OFF);
        ivars.plus_hover_fade.set(Fade::OFF);
        ivars.overview_hover_fade.set(Fade::OFF);
        ivars.settings_hover_fade.set(Fade::OFF);
        self.stop_animation_timer_if_idle();
    }

    fn advance_hover_animations(&self, now: Instant) {
        for fade in self.ivars().tab_hover_fades.borrow_mut().iter_mut() {
            *fade = fade.advance(now, TAB_HOVER_FADE);
        }
        for fade in self.ivars().cross_fades.borrow_mut().iter_mut() {
            *fade = fade.advance(now, CLOSE_FADE);
        }
    }

    fn hover_animation_active(&self) -> bool {
        self.ivars()
            .tab_hover_fades
            .borrow()
            .iter()
            .any(|fade| fade.active())
            || self
                .ivars()
                .cross_fades
                .borrow()
                .iter()
                .any(|fade| fade.active())
    }

    fn stop_animation_timer_if_idle(&self) {
        let ivars = self.ivars();
        if !self.hover_animation_active()
            && !ivars.close_target_fade.get().active()
            && !ivars.plus_hover_fade.get().active()
            && !ivars.overview_hover_fade.get().active()
            && !ivars.settings_hover_fade.get().active()
            && !ivars.selection_fade.get().active()
            && !self.structure_animation_active()
            && !self.drag_autoscroll_active()
            && !ivars
                .drag_slides
                .borrow()
                .iter()
                .any(|slide| slide.active())
            && let Some(timer) = ivars.animation_timer.borrow_mut().take()
        {
            timer.invalidate();
        }
    }

    /// Continues native-style overflow scrolling while the pointer is held at an edge.
    /// This is deliberately folded into the existing finite interaction timer: there is
    /// no idle work, and releasing/cancelling the drag invalidates the timer immediately.
    fn drag_autoscroll_active(&self) -> bool {
        let Some(drag) = self.ivars().drag.get().filter(|drag| drag.active) else {
            return false;
        };
        let layout = self.ivars().layout.borrow();
        let factor = drag_edge_scroll_factor(
            layout.strip_rect(),
            drag.current.x,
            crate::settings_ui::zoom(),
        );
        (factor < 0.0 && layout.scroll_offset() > 0.0)
            || (factor > 0.0 && layout.scroll_offset() < layout.max_scroll())
    }

    fn reset_drag_edge_scroll(&self) {
        self.ivars().drag_edge_direction.set(0);
        self.ivars().drag_edge_started.set(None);
        self.ivars().drag_edge_last_tick.set(None);
    }

    fn drag_edge_scroll_step(&self, x: f64, now: Instant) -> f64 {
        let factor = {
            let layout = self.ivars().layout.borrow();
            drag_edge_scroll_factor(layout.strip_rect(), x, crate::settings_ui::zoom())
        };
        let direction = if factor < 0.0 {
            -1
        } else if factor > 0.0 {
            1
        } else {
            0
        };
        if direction == 0 {
            self.reset_drag_edge_scroll();
            return 0.0;
        }
        if self.ivars().drag_edge_direction.replace(direction) != direction {
            self.ivars().drag_edge_started.set(Some(now));
            self.ivars().drag_edge_last_tick.set(None);
        }
        let started = self.ivars().drag_edge_started.get().unwrap_or(now);
        let held = now.saturating_duration_since(started).as_secs_f64();
        let dt = self
            .ivars()
            .drag_edge_last_tick
            .replace(Some(now))
            .map_or(HOVER_FRAME_INTERVAL, |last| {
                now.saturating_duration_since(last).as_secs_f64()
            });
        let mut layout = self.ivars().layout.borrow_mut();
        apply_drag_edge_scroll(&mut layout, x, crate::settings_ui::zoom(), held, dt)
    }

    fn advance_drag_autoscroll(&self) {
        let Some(mut drag) = self.ivars().drag.get().filter(|drag| drag.active) else {
            return;
        };
        let (changed, next_target) = {
            let delta = self.drag_edge_scroll_step(drag.current.x, Instant::now());
            let layout = self.ivars().layout.borrow();
            if delta == 0.0 {
                (false, drag.target)
            } else {
                let Some(source) = layout.tabs().get(drag.source) else {
                    return;
                };
                let strip = layout.strip_rect();
                let ghost_left = (drag.current.x - drag.grab_offset_x)
                    .clamp(strip.x, (strip.right() - source.rect.width).max(strip.x));
                let ghost_right = ghost_left + source.rect.width;
                (
                    true,
                    drag_target_at(
                        drag.source,
                        drag.target,
                        delta,
                        ghost_left,
                        ghost_right,
                        layout.tabs(),
                    ),
                )
            }
        };
        if !changed {
            return;
        }
        self.sync_accessibility_frames();
        if next_target != drag.target {
            drag.target = next_target;
            self.aim_drag_slides(drag.source, drag.target);
        }
        self.ivars().drag.set(Some(drag));
    }

    fn finish_all_motion(&self) {
        let settle_fade = |fade: &mut Fade| {
            fade.value = fade.target;
            fade.from = fade.target;
            fade.started = None;
        };
        let settle_slide = |slide: &mut Slide| {
            slide.value = slide.target;
            slide.from = slide.target;
            slide.started = None;
        };
        let ivars = self.ivars();
        for fade in ivars.tab_hover_fades.borrow_mut().iter_mut() {
            settle_fade(fade);
        }
        for fade in ivars.cross_fades.borrow_mut().iter_mut() {
            settle_fade(fade);
        }
        for fade in ivars.structure_fades.borrow_mut().iter_mut() {
            settle_fade(fade);
        }
        let mut close = ivars.close_target_fade.get();
        settle_fade(&mut close);
        ivars.close_target_fade.set(close);
        let mut plus = ivars.plus_hover_fade.get();
        settle_fade(&mut plus);
        ivars.plus_hover_fade.set(plus);
        let mut overview = ivars.overview_hover_fade.get();
        settle_fade(&mut overview);
        ivars.overview_hover_fade.set(overview);
        let mut settings = ivars.settings_hover_fade.get();
        settle_fade(&mut settings);
        ivars.settings_hover_fade.set(settings);
        for slide in ivars.structure_slides.borrow_mut().iter_mut() {
            settle_slide(slide);
        }
        for slide in ivars.drag_slides.borrow_mut().iter_mut() {
            settle_slide(slide);
        }
        let mut plus_slide = ivars.plus_slide.get();
        settle_slide(&mut plus_slide);
        ivars.plus_slide.set(plus_slide);
        self.reset_selection_animation();
        if let Some(timer) = ivars.animation_timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    fn close_rect_at(&self, index: usize) -> Option<NSRect> {
        Some(close_rect(
            self.rendered_tab_rect(index)?,
            crate::settings_ui::zoom(),
        ))
    }

    /// Updates only AX labels whose OSC/rename text changed. Geometry is refreshed after
    /// layout; the remaining controls and their help never need to be republished for a
    /// title-only generation.
    fn sync_changed_accessibility_labels(&self) {
        let labels = self.ivars().labels.borrow();
        let changed = self.ivars().changed_label_indices.borrow();
        let buttons = self.ivars().accessibility_buttons.borrow();
        let mut published = self.ivars().accessibility_labels.borrow_mut();
        for index in changed.iter().copied() {
            let (Some(label), Some(button), Some(previous)) = (
                labels.get(index),
                buttons.get(index),
                published.get_mut(index),
            ) else {
                continue;
            };
            let accessible = if label.is_empty() {
                "Untitled Terminal Tab"
            } else {
                label
            };
            if previous != accessible {
                accessible.clone_into(previous);
                button.setAccessibilityLabel(Some(&NSString::from_str(accessible)));
            }
        }
    }

    /// Maintains borderless AppKit controls for VoiceOver, keyboard focus and accessibility
    /// automation. Capacity is retained and metadata changes only on model generations;
    /// normal drawing and pointer routing stay in this one lightweight header view.
    fn sync_accessibility_controls(&self) {
        let labels = self.ivars().labels.borrow();
        let selected = self.ivars().selected.get();
        let desired = labels.len() + 3;
        let mut buttons = self.ivars().accessibility_buttons.borrow_mut();
        let structure_changed = buttons.len() != desired;
        while buttons.len() < desired {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let button = NSButton::initWithFrame(NSButton::alloc(mtm), NSRect::ZERO);
            button.setTitle(&NSString::from_str(""));
            button.setBordered(false);
            button.setTransparent(false);
            button.setRefusesFirstResponder(false);
            button.setFocusRingType(NSFocusRingType::Default);
            button.setAccessibilityElement(true);
            button.setAccessibilityEnabled(true);
            unsafe {
                button.setTarget(Some(self.as_ref()));
                button.setAction(Some(sel!(accessibilityControlPressed:)));
            }
            self.addSubview(&button);
            buttons.push(button);
        }
        while buttons.len() > desired {
            if let Some(button) = buttons.pop() {
                button.removeFromSuperview();
            }
        }
        if structure_changed {
            self.setAccessibilityElement(true);
            self.setAccessibilityRole(Some(unsafe { NSAccessibilityTabGroupRole }));
            self.setAccessibilityLabel(Some(&NSString::from_str("Terminal Tabs")));
        }
        let mut published_labels = self.ivars().accessibility_labels.borrow_mut();
        published_labels.truncate(labels.len());
        let missing_label_capacity = labels.len().saturating_sub(published_labels.len());
        published_labels.reserve(missing_label_capacity);
        for (index, label) in labels.iter().enumerate() {
            let button = &buttons[index];
            button.setHidden(false);
            let accessible_label = if label.is_empty() {
                "Untitled Terminal Tab"
            } else {
                label
            };
            let label_changed = published_labels
                .get(index)
                .is_none_or(|published| published != accessible_label);
            if label_changed {
                if let Some(published) = published_labels.get_mut(index) {
                    accessible_label.clone_into(published);
                } else {
                    published_labels.push(accessible_label.to_owned());
                }
                button.setAccessibilityLabel(Some(&NSString::from_str(accessible_label)));
            }
            if structure_changed {
                button.setTag(index as isize);
                button.setAccessibilityRole(Some(unsafe { NSAccessibilityRadioButtonRole }));
                button.setAccessibilityHelp(Some(&NSString::from_str(&format!(
                    "Terminal tab {} of {}",
                    index + 1,
                    labels.len()
                ))));
            }
            button.setAccessibilitySelected(selected == Some(index));
        }
        if structure_changed && let Some(button) = buttons.get(labels.len()) {
            button.setTag(AX_PLUS_TAG);
            button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
            button.setAccessibilityLabel(Some(&NSString::from_str("New Tab")));
            button.setAccessibilityHelp(Some(&NSString::from_str(
                "Create a terminal tab in this window",
            )));
            button.setAccessibilitySelected(false);
            button.setToolTip(Some(&NSString::from_str("New Tab (⌘T)")));
        }
        if let Some(button) = buttons.get(labels.len()) {
            button.setHidden(false);
        }
        if structure_changed && let Some(button) = buttons.get(labels.len() + 1) {
            button.setTag(AX_OVERVIEW_TAG);
            button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
            button.setAccessibilityLabel(Some(&NSString::from_str("Show All Tabs")));
            button.setAccessibilityHelp(Some(&NSString::from_str(
                "Choose a terminal tab from the complete list",
            )));
            button.setAccessibilitySelected(false);
            button.setToolTip(Some(&NSString::from_str("Show All Tabs (⌘⇧\\)")));
        }
        if let Some(button) = buttons.get(labels.len() + 1) {
            button.setHidden(!self.ivars().layout.borrow().has_overflow());
        }
        if structure_changed && let Some(button) = buttons.get(labels.len() + 2) {
            button.setTag(AX_SETTINGS_TAG);
            button.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
            button.setAccessibilityLabel(Some(&NSString::from_str("Settings")));
            button.setAccessibilityHelp(Some(&NSString::from_str("Open Metalterm Settings")));
            button.setAccessibilitySelected(false);
            button.setToolTip(Some(&NSString::from_str("Settings (⌘,)")));
        }
        if let Some(button) = buttons.get(labels.len() + 2) {
            button.setHidden(false);
        }
        drop(buttons);
        drop(labels);
        self.sync_accessibility_frames();
    }

    fn with_pressed_control(&self, control: ControlKind, action: impl FnOnce()) {
        self.ivars().pressed_control.set(Some(control));
        self.invalidate();
        self.displayIfNeeded();
        action();
        self.ivars().pressed_control.set(None);
        self.invalidate();
    }

    /// Geometry-only refresh used during resize and overflow scrolling. It allocates
    /// nothing and does not rebuild labels or accessibility metadata on pointer motion.
    fn sync_accessibility_frames(&self) {
        let layout = self.ivars().layout.borrow();
        let buttons = self.ivars().accessibility_buttons.borrow();
        let strip = layout.strip_rect();
        for (index, geometry) in layout.tabs().iter().enumerate() {
            if let Some(button) = buttons.get(index) {
                if let Some(frame) = accessibility_tab_frame(geometry.rect, strip) {
                    if button.isHidden() {
                        button.setHidden(false);
                    }
                    set_frame_if_changed(button, frame);
                } else if !button.isHidden() {
                    // Off-strip native controls otherwise make a 50-tab edge drag perform
                    // 3,000 AppKit frame mutations per second. The complete keyboard/VO
                    // route remains the pinned Show All Tabs control.
                    button.setHidden(true);
                }
            }
        }
        let tabs = layout.tabs().len();
        if let Some(button) = buttons.get(tabs) {
            let rect = layout.plus_rect();
            set_frame_if_changed(
                button,
                NSRect::new(
                    NSPoint::new(rect.x, rect.y),
                    objc2_foundation::NSSize::new(rect.width, rect.height),
                ),
            );
        }
        if let Some(button) = buttons.get(tabs + 1) {
            let rect = layout.overview_rect();
            let hidden = !layout.has_overflow();
            if button.isHidden() != hidden {
                button.setHidden(hidden);
            }
            set_frame_if_changed(
                button,
                NSRect::new(
                    NSPoint::new(rect.x, rect.y),
                    objc2_foundation::NSSize::new(rect.width, rect.height),
                ),
            );
        }
        if let Some(button) = buttons.get(tabs + 2) {
            set_frame_if_changed(
                button,
                settings_hit_rect(self.bounds(), crate::settings_ui::zoom()),
            );
        }
    }

    fn replace_tracking_area(&self) {
        let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
        if let Some(previous) = self.ivars().tracking_area.borrow_mut().take() {
            self.removeTrackingArea(&previous);
        }
        let owner: &AnyObject = unsafe { &*(self as *const Self as *const AnyObject) };
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect
            | NSTrackingAreaOptions::EnabledDuringMouseDrag;
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(owner),
                None,
            )
        };
        self.addTrackingArea(&area);
        *self.ivars().tracking_area.borrow_mut() = Some(area);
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

fn set_frame_if_changed(view: &NSView, frame: NSRect) {
    if view.frame() != frame {
        view.setFrame(frame);
    }
}

fn accessibility_tab_frame(
    tab: mt_gpu::tab_layout::Rect,
    strip: mt_gpu::tab_layout::Rect,
) -> Option<NSRect> {
    let left = tab.x.max(strip.x);
    let right = tab.right().min(strip.right());
    (right > left).then(|| {
        NSRect::new(
            NSPoint::new(left, tab.y),
            objc2_foundation::NSSize::new(right - left, tab.height),
        )
    })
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

fn header_leading_reserved_width(fullscreen: bool) -> f64 {
    if fullscreen {
        0.0
    } else {
        TRAFFIC_LIGHTS_RESERVED_WIDTH
    }
}

/// Maps trackpad/wheel motion to the tab strip. Horizontal gestures win when present;
/// Shift explicitly maps a vertical wheel to horizontal, and an ordinary vertical wheel
/// remains useful over this otherwise non-scrolling header. Non-precise wheel ticks are
/// converted to points so one notch produces a deliberate but bounded step.
fn tab_scroll_delta(x: f64, y: f64, shift: bool, precise: bool) -> f64 {
    let raw = if shift {
        y
    } else if x.abs() > y.abs() {
        x
    } else {
        y
    };
    if !raw.is_finite() {
        return 0.0;
    }
    -raw * if precise { 1.0 } else { 18.0 }
}

fn drag_edge_scroll_factor(strip: mt_gpu::tab_layout::Rect, x: f64, zoom: f64) -> f64 {
    let edge = (24.0 * zoom).min(strip.width / 2.0);
    if edge <= 0.0 {
        return 0.0;
    }
    if x < strip.x + edge {
        -((strip.x + edge - x) / edge).clamp(0.0, 1.0)
    } else if x > strip.right() - edge {
        ((x - (strip.right() - edge)) / edge).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn drag_edge_scroll_delta(
    strip: mt_gpu::tab_layout::Rect,
    x: f64,
    zoom: f64,
    held_seconds: f64,
    dt_seconds: f64,
) -> f64 {
    let factor = drag_edge_scroll_factor(strip, x, zoom);
    if factor == 0.0 || !dt_seconds.is_finite() || dt_seconds <= 0.0 {
        return 0.0;
    }
    let ramp = (held_seconds / EDGE_SCROLL_RAMP_SECONDS).clamp(0.0, 1.0);
    let velocity = EDGE_SCROLL_BASE_PPS + (EDGE_SCROLL_MAX_PPS - EDGE_SCROLL_BASE_PPS) * ramp;
    factor * velocity * dt_seconds.min(0.05)
}

/// Applies one frame of edge scrolling and returns the actual movement after bounds.
/// Returning the applied delta, rather than the requested one, keeps midpoint crossing
/// correct at either end of the strip and lets the finite timer stop at the boundary.
fn apply_drag_edge_scroll(
    layout: &mut TabLayout,
    x: f64,
    zoom: f64,
    held_seconds: f64,
    dt_seconds: f64,
) -> f64 {
    let requested = drag_edge_scroll_delta(layout.strip_rect(), x, zoom, held_seconds, dt_seconds);
    let before = layout.scroll_offset();
    if requested == 0.0 || !layout.set_scroll_offset(before + requested) {
        return 0.0;
    }
    layout.scroll_offset() - before
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitlebarDoubleClick {
    Minimize,
    Zoom,
    None,
}

fn titlebar_double_click(value: Option<&str>) -> TitlebarDoubleClick {
    match value {
        Some(value) if value.eq_ignore_ascii_case("minimize") => TitlebarDoubleClick::Minimize,
        Some(value)
            if value.eq_ignore_ascii_case("maximize") || value.eq_ignore_ascii_case("zoom") =>
        {
            TitlebarDoubleClick::Zoom
        }
        _ => TitlebarDoubleClick::None,
    }
}

fn perform_titlebar_double_click(window: &NSWindow) {
    let key = NSString::from_str("AppleActionOnDoubleClick");
    let value = NSUserDefaults::standardUserDefaults().stringForKey(&key);
    let value = value.map(|value| value.to_string());
    match titlebar_double_click(value.as_deref()) {
        TitlebarDoubleClick::Minimize => window.performMiniaturize(None),
        TitlebarDoubleClick::Zoom => window.zoom(None),
        TitlebarDoubleClick::None => {}
    }
}

fn draw_tab_title(
    run: &mut TabTitleRun,
    measured_width: f64,
    tab: NSRect,
    trailing_reserved: f64,
    font: &objc2_app_kit::NSFont,
    ink: &objc2_app_kit::NSColor,
) {
    // CoreText width is retained with the tab layout and changes only with label/zoom.
    // Animations redraw at 60 Hz, so measuring every visible title here would turn a
    // short hover into dozens of NSString/attribute-dictionary allocations per tab.
    let width = measured_width.max(0.0);
    let inset = TAB_PADDING * crate::settings_ui::zoom();
    let centred_x = tab.origin.x + (tab.size.width - width) / 2.0;
    let available_right = tab.origin.x + tab.size.width - trailing_reserved;
    let y = centred_ink_origin_y(tab, font, font.capHeight());
    if width <= (tab.size.width - 2.0 * inset - trailing_reserved).max(0.0)
        && centred_x >= tab.origin.x
        && centred_x + width <= available_right
    {
        run.draw(NSPoint::new(centred_x, y), None, ink);
        return;
    }
    let rect = NSRect::new(
        NSPoint::new(tab.origin.x + inset, y),
        objc2_foundation::NSSize::new(
            (tab.size.width - 2.0 * inset - trailing_reserved).max(0.0),
            (font.ascender() - font.descender()).max(font.pointSize()),
        ),
    );
    run.draw(rect.origin, Some(rect), ink);
}

fn centred_ink_origin_y(rect: NSRect, font: &objc2_app_kit::NSFont, ink_height: f64) -> f64 {
    rect.origin.y + rect.size.height / 2.0 - font.ascender() + ink_height / 2.0
}

fn close_rect(tab: NSRect, zoom: f64) -> NSRect {
    let width = (CLOSE_HIT_WIDTH * zoom).min(tab.size.width);
    NSRect::new(
        NSPoint::new(tab.origin.x + tab.size.width - width, tab.origin.y),
        objc2_foundation::NSSize::new(width, tab.size.height),
    )
}

fn fill_tab_shape(context: &CGContext, rect: NSRect, radius: f64) {
    let x = rect.origin.x;
    let y = rect.origin.y;
    let right = x + rect.size.width;
    let bottom = y + rect.size.height;
    let radius = radius
        .max(0.0)
        .min(rect.size.width / 2.0)
        .min(rect.size.height);
    // The header's capsule has rounded top corners and deliberately square bottom corners.
    // Building it directly in the current CGContext avoids one autoreleased NSBezierPath
    // for every visible tab on every 60 Hz interaction frame.
    CGContext::begin_path(Some(context));
    CGContext::move_to_point(Some(context), x, bottom);
    CGContext::add_line_to_point(Some(context), x, y + radius);
    CGContext::add_arc_to_point(Some(context), x, y, x + radius, y, radius);
    CGContext::add_line_to_point(Some(context), right - radius, y);
    CGContext::add_arc_to_point(Some(context), right, y, right, y + radius, radius);
    CGContext::add_line_to_point(Some(context), right, bottom);
    CGContext::close_path(Some(context));
    CGContext::fill_path(Some(context));
}

fn fill_control_shape(_context: &CGContext, rect: mt_gpu::tab_layout::Rect, zoom: f64) {
    let inset = CONTROL_VISUAL_INSET * zoom;
    let visual = NSRect::new(
        NSPoint::new(rect.x + inset, rect.y + inset),
        objc2_foundation::NSSize::new(
            (rect.width - 2.0 * inset).max(0.0),
            (rect.height - 2.0 * inset).max(0.0),
        ),
    );
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        visual,
        CONTROL_RADIUS * zoom,
        CONTROL_RADIUS * zoom,
    )
    .fill();
}

fn control_fill(palette: &Palette, hover: f64, pressed: bool) -> Retained<NSColor> {
    if pressed {
        Palette::mix(&palette.control_hover, &palette.fg, 0.12)
    } else {
        Palette::wash(&palette.control_hover, hover)
    }
}

fn control_symbol_pair(
    name: &str,
    description: &str,
    point_size: f64,
    palette: &Palette,
) -> [Option<Retained<NSImage>>; 2] {
    let symbol = NSString::from_str(name);
    let description = NSString::from_str(description);
    let base =
        NSImage::imageWithSystemSymbolName_accessibilityDescription(&symbol, Some(&description));
    let configured = |ink: &NSColor| {
        let image = base.as_ref()?;
        let size =
            NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, unsafe {
                NSFontWeightMedium
            });
        let colour = NSImageSymbolConfiguration::configurationWithHierarchicalColor(ink);
        let configuration = size.configurationByApplyingConfiguration(&colour);
        image.imageWithSymbolConfiguration(&configuration)
    };
    [configured(&palette.tab_text), configured(&palette.fg)]
}

fn settings_icon_rect(bounds: NSRect, zoom: f64) -> NSRect {
    let size = SETTINGS_GLYPH_SIZE * zoom;
    NSRect::new(
        NSPoint::new(
            (bounds.size.width - SETTINGS_RIGHT_INSET * zoom - size).max(0.0),
            ((bounds.size.height - size) / 2.0).max(0.0),
        ),
        objc2_foundation::NSSize::new(size, size),
    )
}

fn settings_hit_rect(bounds: NSRect, zoom: f64) -> NSRect {
    let icon = settings_icon_rect(bounds, zoom);
    let size = SETTINGS_HIT_SIZE * zoom;
    NSRect::new(
        NSPoint::new(
            (icon.origin.x - (size - icon.size.width) / 2.0)
                .clamp(0.0, (bounds.size.width - size).max(0.0)),
            (icon.origin.y - (size - icon.size.height) / 2.0)
                .clamp(0.0, (bounds.size.height - size).max(0.0)),
        ),
        objc2_foundation::NSSize::new(size, size),
    )
}

fn should_detach_tab(current: NSPoint, strip: mt_gpu::tab_layout::Rect, threshold: f64) -> bool {
    let outside = if current.y < strip.y {
        strip.y - current.y
    } else if current.y > strip.y + strip.height {
        current.y - (strip.y + strip.height)
    } else {
        0.0
    };
    outside >= threshold
}

fn survivor_transition(
    old_ids: &[TabId],
    old_positions: &[f64],
    id: TabId,
    target_x: f64,
) -> Option<(usize, f64)> {
    let old_index = old_ids.iter().position(|candidate| *candidate == id)?;
    Some((old_index, *old_positions.get(old_index)? - target_x))
}

/// Advances the preview slot only when the edge facing the movement direction crosses
/// the neighbouring tab's midpoint. Keeping the current target makes the threshold
/// reversible: crossing the same midpoint back restores the previous order.
fn drag_target_at(
    source: usize,
    current: usize,
    delta_x: f64,
    leading: f64,
    trailing: f64,
    tabs: &[TabGeometry],
) -> usize {
    if tabs.is_empty() || source >= tabs.len() {
        return source;
    }
    let mut target = current.min(tabs.len() - 1);
    if delta_x < 0.0 {
        while target > 0 {
            let neighbour = if target > source { target } else { target - 1 };
            let midpoint = tabs[neighbour].rect.x + tabs[neighbour].rect.width / 2.0;
            let crossed = if target > source {
                trailing <= midpoint
            } else {
                leading < midpoint
            };
            if !crossed {
                break;
            }
            target -= 1;
        }
    } else if delta_x > 0.0 {
        while target + 1 < tabs.len() {
            let neighbour = if target < source { target } else { target + 1 };
            let midpoint = tabs[neighbour].rect.x + tabs[neighbour].rect.width / 2.0;
            let crossed = if target < source {
                leading >= midpoint
            } else {
                trailing > midpoint
            };
            if !crossed {
                break;
            }
            target += 1;
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessibility_frames_exist_only_for_the_visible_strip_intersection() {
        let strip = mt_gpu::tab_layout::Rect {
            x: 100.0,
            y: 8.0,
            width: 300.0,
            height: 32.0,
        };
        let tab = |x, width| mt_gpu::tab_layout::Rect {
            x,
            y: 8.0,
            width,
            height: 32.0,
        };
        assert_eq!(accessibility_tab_frame(tab(20.0, 80.0), strip), None);
        assert_eq!(accessibility_tab_frame(tab(400.0, 80.0), strip), None);
        assert_eq!(
            accessibility_tab_frame(tab(80.0, 80.0), strip),
            Some(NSRect::new(
                NSPoint::new(100.0, 8.0),
                objc2_foundation::NSSize::new(60.0, 32.0),
            ))
        );
        assert_eq!(
            accessibility_tab_frame(tab(360.0, 80.0), strip),
            Some(NSRect::new(
                NSPoint::new(360.0, 8.0),
                objc2_foundation::NSSize::new(40.0, 32.0),
            ))
        );
    }

    #[test]
    fn fade_finishes_at_the_requested_duration() {
        let start = Instant::now();
        let fade = Fade::OFF.aim(1.0, start, TAB_HOVER_FADE);
        assert!(fade.active());
        let halfway = fade.advance(start + TAB_HOVER_FADE / 2, TAB_HOVER_FADE);
        assert!((halfway.value - 0.5).abs() < 1e-9);
        let finished = halfway.advance(start + TAB_HOVER_FADE, TAB_HOVER_FADE);
        assert_eq!(finished.value, 1.0);
        assert!(!finished.active());
    }

    #[test]
    fn reversing_a_fade_continues_from_its_current_opacity() {
        let start = Instant::now();
        let entering = Fade::OFF.aim(1.0, start, CLOSE_FADE);
        let halfway = entering.advance(start + CLOSE_FADE / 2, CLOSE_FADE);
        let reversed = halfway.aim(0.0, start + CLOSE_FADE / 2, CLOSE_FADE);
        assert!((reversed.value - halfway.value).abs() < f64::EPSILON);
        assert!(reversed.active());
        let finished = reversed.advance(start + CLOSE_FADE + CLOSE_FADE / 2, CLOSE_FADE);
        assert_eq!(finished.value, 0.0);
        assert!(!finished.active());
    }

    #[test]
    fn reduced_motion_fades_land_immediately_without_a_timer() {
        let fade = Fade::OFF.aim(1.0, Instant::now(), Duration::ZERO);
        assert_eq!(fade.value, 1.0);
        assert_eq!(fade.target, 1.0);
        assert!(!fade.active());
    }

    #[test]
    fn fullscreen_reclaims_the_hidden_traffic_light_reservation() {
        assert_eq!(header_leading_reserved_width(false), 78.0);
        assert_eq!(header_leading_reserved_width(true), 0.0);
    }

    #[test]
    fn close_hover_never_transfers_to_another_tab() {
        let highlighted = Fade {
            value: 1.0,
            from: 1.0,
            target: 1.0,
            started: None,
        };
        assert_eq!(
            close_fade_after_tab_change(Some(0), Some(1), highlighted).value,
            0.0
        );
        assert_eq!(
            close_fade_after_tab_change(Some(1), Some(1), highlighted).value,
            1.0
        );
    }

    #[test]
    fn direct_tab_to_tab_hover_crossfades_both_crosses() {
        let start = Instant::now();
        let visible = Fade {
            value: 1.0,
            from: 1.0,
            target: 1.0,
            started: None,
        };
        let mut fades = [visible, Fade::OFF];

        aim_tab_fades(&mut fades, Some(1), start, CLOSE_FADE);
        let halfway = start + CLOSE_FADE / 2;
        for fade in &mut fades {
            *fade = fade.advance(halfway, CLOSE_FADE);
        }

        assert!((fades[0].value - 0.5).abs() < 1e-9);
        assert!((fades[1].value - 0.5).abs() < 1e-9);
        assert!(fades[0].active());
        assert!(fades[1].active());
    }

    #[test]
    fn tab_hover_opacity_follows_stable_identity_after_reorder() {
        let mut order = crate::tab_model::TabOrder::new();
        let first = order.push_selected();
        let second = order.push_selected();
        let old_ids = order.ids().to_vec();
        let visible = Fade {
            value: 1.0,
            from: 1.0,
            target: 1.0,
            started: None,
        };

        assert!(order.reorder(second, 0));
        let remapped = remap_tab_fades(&old_ids, order.ids(), &[Fade::OFF, visible]);

        assert_eq!(order.ids(), &[second, first]);
        assert_eq!(remapped[0].value, 1.0);
        assert_eq!(remapped[1].value, 0.0);
    }

    #[test]
    fn closing_a_middle_tab_preserves_survivor_identity_for_slide_offsets() {
        let mut order = crate::tab_model::TabOrder::new();
        let first = order.push_selected();
        let middle = order.push_selected();
        let last = order.push_selected();
        let old_ids = order.ids().to_vec();
        let old_positions = [78.0, 180.0, 282.0];
        order.remove(middle).unwrap();

        assert_eq!(
            survivor_transition(&old_ids, &old_positions, first, 78.0),
            Some((0, 0.0))
        );
        assert_eq!(
            survivor_transition(&old_ids, &old_positions, last, 180.0),
            Some((2, 102.0))
        );
        let new_id = order.push_selected();
        assert_eq!(
            survivor_transition(&old_ids, &old_positions, new_id, 282.0),
            None
        );
    }

    #[test]
    fn structural_slide_uses_the_full_two_hundred_millisecond_curve() {
        let start = Instant::now();
        let slide = Slide::from_offset(102.0, start);
        let halfway = slide.advance_over(start + STRUCTURE_SLIDE / 2, STRUCTURE_SLIDE);
        assert!((halfway.value - 51.0).abs() < 1e-9);
        let finished = halfway.advance_over(start + STRUCTURE_SLIDE, STRUCTURE_SLIDE);
        assert_eq!(finished.value, 0.0);
        assert!(!finished.active());
    }

    fn geometry(x: f64) -> TabGeometry {
        TabGeometry {
            rect: mt_gpu::tab_layout::Rect {
                x,
                y: 0.0,
                width: 100.0,
                height: 34.0,
            },
            ..TabGeometry::default()
        }
    }

    #[test]
    fn drag_preview_crosses_and_recrosses_the_same_left_midpoint() {
        let tabs = [geometry(0.0), geometry(100.0), geometry(200.0)];
        assert_eq!(drag_target_at(2, 2, -1.0, 150.0, 250.0, &tabs), 2);
        assert_eq!(drag_target_at(2, 2, -1.0, 149.0, 249.0, &tabs), 1);
        assert_eq!(drag_target_at(2, 1, 1.0, 149.0, 249.0, &tabs), 1);
        assert_eq!(drag_target_at(2, 1, 1.0, 150.0, 250.0, &tabs), 2);
    }

    #[test]
    fn tab_detach_requires_an_intentional_vertical_drag_in_either_direction() {
        let strip = mt_gpu::tab_layout::Rect {
            x: 80.0,
            y: 0.0,
            width: 600.0,
            height: 34.0,
        };
        assert!(!should_detach_tab(NSPoint::new(120.0, -23.0), strip, 24.0));
        assert!(should_detach_tab(NSPoint::new(120.0, -24.0), strip, 24.0));
        assert!(should_detach_tab(NSPoint::new(120.0, 58.0), strip, 24.0));
        assert!(!should_detach_tab(NSPoint::new(650.0, 33.0), strip, 24.0));
    }

    #[test]
    fn horizontal_reorder_distance_cannot_block_a_later_vertical_tear_off() {
        let strip = mt_gpu::tab_layout::Rect {
            x: 80.0,
            y: 0.0,
            width: 900.0,
            height: 34.0,
        };
        // A 500-point horizontal leg remains a reorder while it is inside the strip.
        assert!(!should_detach_tab(NSPoint::new(620.0, 17.0), strip, 24.0));
        // The following vertical leg tears off based on spatial exit, independently of
        // the already accumulated horizontal distance.
        assert!(should_detach_tab(NSPoint::new(620.0, 58.0), strip, 24.0));
    }

    #[test]
    fn drag_preview_can_cross_multiple_tabs_in_one_pointer_event() {
        let tabs = [
            geometry(0.0),
            geometry(100.0),
            geometry(200.0),
            geometry(300.0),
        ];
        assert_eq!(drag_target_at(3, 3, -240.0, 40.0, 140.0, &tabs), 0);
        assert_eq!(drag_target_at(0, 0, 240.0, 260.0, 360.0, &tabs), 3);
    }

    #[test]
    fn reversing_a_tab_slide_keeps_its_current_position() {
        let start = Instant::now();
        let moving = Slide::REST.aim(102.0, start);
        let halfway = moving.advance(start + DRAG_SLIDE / 2);
        let reversed = halfway.aim(0.0, start + DRAG_SLIDE / 2);
        assert!((reversed.value - halfway.value).abs() < f64::EPSILON);
        assert!(reversed.active());
    }

    #[test]
    fn wheel_and_trackpad_motion_map_to_bounded_horizontal_strip_motion() {
        assert_eq!(tab_scroll_delta(-3.0, 0.0, false, true), 3.0);
        assert_eq!(tab_scroll_delta(0.0, -2.0, true, true), 2.0);
        assert_eq!(tab_scroll_delta(0.0, -1.0, false, false), 18.0);
        assert_eq!(tab_scroll_delta(f64::NAN, 1.0, false, true), -1.0);
        assert_eq!(tab_scroll_delta(f64::NAN, f64::NAN, false, true), 0.0);
    }

    #[test]
    fn drag_edge_scrolls_only_inside_the_two_edge_zones() {
        let strip = mt_gpu::tab_layout::Rect {
            x: 80.0,
            y: 0.0,
            width: 400.0,
            height: 34.0,
        };
        assert!(drag_edge_scroll_delta(strip, 81.0, 1.0, 0.0, 1.0 / 60.0) < 0.0);
        assert_eq!(
            drag_edge_scroll_delta(strip, 280.0, 1.0, 0.0, 1.0 / 60.0),
            0.0
        );
        assert!(drag_edge_scroll_delta(strip, 479.0, 1.0, 0.0, 1.0 / 60.0) > 0.0);
        assert_eq!(
            drag_edge_scroll_delta(Default::default(), 0.0, 1.0, 0.0, 1.0 / 60.0),
            0.0
        );
    }

    #[test]
    fn a_stationary_edge_drag_keeps_scrolling_until_the_exact_bound() {
        let mut layout = TabLayout::new();
        let tabs = vec![TabInput::default(); 20];
        layout.rebuild(
            LayoutInput {
                window_width: 500.0,
                leading_reserved_width: 78.0,
                trailing_reserved_width: 52.0,
                ..LayoutInput::default()
            },
            &tabs,
            0.0,
        );
        let x = layout.strip_rect().right() - 1.0;
        let mut frames = 0;
        while apply_drag_edge_scroll(&mut layout, x, 1.0, frames as f64 / 60.0, 1.0 / 60.0) > 0.0 {
            frames += 1;
            assert!(frames < 10_000, "edge scrolling must converge");
        }
        assert!(
            frames > 1,
            "a held pointer advances across multiple timer frames"
        );
        assert_eq!(layout.scroll_offset(), layout.max_scroll());
        assert_eq!(
            apply_drag_edge_scroll(&mut layout, x, 1.0, 10.0, 1.0 / 60.0),
            0.0
        );
    }

    #[test]
    fn edge_scroll_accelerates_and_is_time_based() {
        let strip = mt_gpu::tab_layout::Rect {
            x: 80.0,
            y: 0.0,
            width: 400.0,
            height: 34.0,
        };
        let cold = drag_edge_scroll_delta(strip, 479.0, 1.0, 0.0, 1.0 / 60.0);
        let held = drag_edge_scroll_delta(strip, 479.0, 1.0, 1.0, 1.0 / 60.0);
        assert!(held > cold * 3.0);

        let one_frame = drag_edge_scroll_delta(strip, 479.0, 1.0, 1.0, 1.0 / 60.0);
        let two_half_frames = 2.0 * drag_edge_scroll_delta(strip, 479.0, 1.0, 1.0, 1.0 / 120.0);
        assert!((one_frame - two_half_frames).abs() < 1e-9);
    }

    #[test]
    fn empty_header_double_click_obeys_the_macos_titlebar_preference() {
        assert_eq!(
            titlebar_double_click(Some("Minimize")),
            TitlebarDoubleClick::Minimize
        );
        assert_eq!(
            titlebar_double_click(Some("Maximize")),
            TitlebarDoubleClick::Zoom
        );
        assert_eq!(
            titlebar_double_click(Some("None")),
            TitlebarDoubleClick::None
        );
        assert_eq!(titlebar_double_click(None), TitlebarDoubleClick::None);
    }
}
