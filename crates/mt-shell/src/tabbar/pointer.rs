//! Pointer routing: hit testing, press/drag/release, reorder slides, wheel scrolling and hover.

use super::*;

/// Maps trackpad/wheel motion to the tab strip. Horizontal gestures win when present;
/// Shift explicitly maps a vertical wheel to horizontal, and an ordinary vertical wheel
/// remains useful over this otherwise non-scrolling header. Non-precise wheel ticks are
/// converted to points so one notch produces a deliberate but bounded step.
pub(super) fn tab_scroll_delta(x: f64, y: f64, shift: bool, precise: bool) -> f64 {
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

pub(super) fn drag_edge_scroll_factor(strip: mt_gpu::tab_layout::Rect, x: f64, zoom: f64) -> f64 {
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

pub(super) fn drag_edge_scroll_delta(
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
pub(super) fn apply_drag_edge_scroll(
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
pub(super) enum TitlebarDoubleClick {
    Minimize,
    Zoom,
    None,
}

/// Maps the system titlebar preference exactly as a native titlebar reads it.
///
/// The key is absent until the user changes it, and System Settings then shows and
/// performs Zoom — so absence cannot mean "do nothing". Sequoia's `Fill` is the tiled
/// equivalent of Zoom, and the pre-Sequoia `AppleMiniaturizeOnDoubleClick` boolean still
/// decides only when the modern key has never been written.
pub(super) fn titlebar_double_click(
    value: Option<&str>,
    legacy_minimize: bool,
) -> TitlebarDoubleClick {
    match value {
        Some(value) if value.eq_ignore_ascii_case("minimize") => TitlebarDoubleClick::Minimize,
        Some(value) if value.eq_ignore_ascii_case("none") => TitlebarDoubleClick::None,
        Some(_) => TitlebarDoubleClick::Zoom,
        None if legacy_minimize => TitlebarDoubleClick::Minimize,
        None => TitlebarDoubleClick::Zoom,
    }
}

pub(super) fn perform_titlebar_double_click(window: &NSWindow) {
    let defaults = NSUserDefaults::standardUserDefaults();
    let value = defaults
        .stringForKey(&NSString::from_str("AppleActionOnDoubleClick"))
        .map(|value| value.to_string());
    let legacy_minimize = defaults.boolForKey(&NSString::from_str("AppleMiniaturizeOnDoubleClick"));
    match titlebar_double_click(value.as_deref(), legacy_minimize) {
        TitlebarDoubleClick::Minimize => window.performMiniaturize(None),
        TitlebarDoubleClick::Zoom => window.zoom(None),
        TitlebarDoubleClick::None => {}
    }
}

pub(super) fn settings_icon_rect(bounds: NSRect, zoom: f64) -> NSRect {
    let size = SETTINGS_GLYPH_SIZE * zoom;
    let hit_size = SETTINGS_HIT_SIZE * zoom;
    NSRect::new(
        NSPoint::new(
            (bounds.size.width - SETTINGS_RIGHT_INSET * zoom - size).max(0.0),
            ((hit_size - size) / 2.0).max(0.0),
        ),
        objc2_foundation::NSSize::new(size, size),
    )
}

pub(super) fn settings_hit_rect(bounds: NSRect, zoom: f64) -> NSRect {
    let icon = settings_icon_rect(bounds, zoom);
    let size = SETTINGS_HIT_SIZE * zoom;
    NSRect::new(
        NSPoint::new(
            (icon.origin.x - (size - icon.size.width) / 2.0)
                .clamp(0.0, (bounds.size.width - size).max(0.0)),
            0.0,
        ),
        objc2_foundation::NSSize::new(size, size),
    )
}

pub(super) fn point_in_half_open_rect(point: NSPoint, rect: NSRect) -> bool {
    point.x >= rect.origin.x
        && point.x < rect.origin.x + rect.size.width
        && point.y >= rect.origin.y
        && point.y < rect.origin.y + rect.size.height
}

pub(super) fn pinned_overview_display_rect(
    bounds: NSRect,
    control: mt_gpu::tab_layout::Rect,
    zoom: f64,
) -> mt_gpu::tab_layout::Rect {
    let settings = settings_hit_rect(bounds, zoom);
    mt_gpu::tab_layout::Rect {
        x: (settings.origin.x - SETTINGS_ACTION_GAP * zoom - control.width).max(0.0),
        y: control.y,
        width: control.width,
        height: control.height,
    }
}

/// The plus and chevron exchange one 34-point slot at the overflow boundary. Reveal
/// only the part of the chevron the moving plus has actually vacated; this keeps draw,
/// pointer ownership and Accessibility non-overlapping throughout both directions.
pub(super) fn visible_overview_rect(
    overview: mt_gpu::tab_layout::Rect,
    plus: mt_gpu::tab_layout::Rect,
) -> mt_gpu::tab_layout::Rect {
    let left = overview.x.max(plus.right());
    let right = overview.right();
    mt_gpu::tab_layout::Rect {
        x: left.min(right),
        y: overview.y,
        width: (right - left).max(0.0),
        height: overview.height,
    }
}

pub(super) fn ns_rect_to_layout_rect(rect: NSRect) -> mt_gpu::tab_layout::Rect {
    mt_gpu::tab_layout::Rect {
        x: rect.origin.x,
        y: rect.origin.y,
        width: rect.size.width,
        height: rect.size.height,
    }
}

/// Vertical exit is measured from the tab strip, horizontal exit from the whole header.
///
/// When few tabs fit at their preferred width the strip ends long before the window does;
/// measuring horizontal exit from the strip turned a slight overshoot while reordering to
/// the last slot into a window tear-off. The header's own empty space already clamps the
/// ghost to the end slot, so only leaving the window sideways means "take this tab out".
pub(super) fn should_detach_tab(
    current: NSPoint,
    strip: mt_gpu::tab_layout::Rect,
    header_width: f64,
    threshold: f64,
) -> bool {
    let outside_y = if current.y < strip.y {
        strip.y - current.y
    } else if current.y > strip.y + strip.height {
        current.y - (strip.y + strip.height)
    } else {
        0.0
    };
    let outside_x = if current.x < 0.0 {
        -current.x
    } else if current.x > header_width {
        current.x - header_width
    } else {
        0.0
    };
    outside_x.max(outside_y) >= threshold
}

/// Advances the preview slot only when the edge facing the movement direction crosses
/// the neighbouring tab's midpoint. Keeping the current target makes the threshold
/// reversible: crossing the same midpoint back restores the previous order.
pub(super) fn drag_target_at(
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

impl TabHeaderView {
    pub(super) fn hit(&self, event: &NSEvent) -> TabHit {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        self.hit_at(point)
    }

    pub(super) fn hit_at(&self, point: NSPoint) -> TabHit {
        // A disabled New Tab still owns its rectangle. Letting it fall through to the drag
        // region made a click on the greyed control start a window drag, and a double-click
        // zoom or minimize the window; the press handler simply ignores it instead.
        if point_in_half_open_rect(point, self.rendered_plus_rect()) {
            return TabHit::Plus;
        }
        if point_in_half_open_rect(point, self.rendered_overview_rect()) {
            return TabHit::Overview;
        }
        let (count, strip, dragged_source, drag_ghost) = {
            let layout = self.ivars().layout.borrow();
            let dragged_source = self
                .ivars()
                .drag
                .get()
                .filter(|drag| drag.active)
                .map(|drag| drag.source);
            (
                layout.tabs().len(),
                structure_clip_rect(layout.strip_rect(), self.ivars().plus_slide.get().value),
                dragged_source,
                dragged_source.and_then(|source| self.internal_drag_ghost_rect(&layout, source)),
            )
        };
        let inside_strip = point.x >= strip.x && point.x < strip.right();
        // Drawing paints the active ghost last, above every ordinary tab.
        if inside_strip
            && let (Some(source), Some(ghost)) = (dragged_source, drag_ghost)
            && NSPointInRect(point, ghost)
        {
            return TabHit::Tab(source);
        }
        // Ordinary tabs are painted from low to high index, so the last intersecting tab
        // is visually on top during release-seeded structure transitions. Route input in
        // the exact reverse order and skip the source whose base rect is replaced by the
        // active ghost.
        for index in (0..count).rev() {
            if dragged_source == Some(index) {
                continue;
            }
            if self
                .rendered_tab_rect(index)
                .is_some_and(|rect| NSPointInRect(point, rect))
                && inside_strip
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

    pub(super) fn mouse_down_inner(&self, event: &NSEvent) {
        self.ivars().drag_mouse_down.borrow_mut().take();
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let initial_hit = self.hit(event);
        let moving_plus_only = initial_hit == TabHit::Plus
            && self.ivars().pointer_close_width.get().is_some()
            && !point_in_half_open_rect(point, {
                let plus = self.ivars().layout.borrow().plus_rect();
                NSRect::new(
                    NSPoint::new(plus.x, plus.y),
                    objc2_foundation::NSSize::new(plus.width, plus.height),
                )
            });
        let pointer_close = match initial_hit {
            TabHit::Tab(index)
                if (self.ivars().hovered.get() == Some(index)
                    || self.ivars().pointer_close_width.get().is_some())
                    && self
                        .close_rect_at(index)
                        .is_some_and(|rect| NSPointInRect(point, rect)) =>
            {
                Some(index)
            }
            _ => None,
        };
        if let Some(index) = pointer_close {
            self.ivars().drag.set(None);
            if self.ivars().pointer_close_width.get().is_none()
                && let Some(width) = self
                    .ivars()
                    .layout
                    .borrow()
                    .tabs()
                    .get(index)
                    .map(|tab| tab.rect.width)
            {
                self.ivars().pointer_close_width.set(Some(width));
            }
            if let Some(window) = self.window() {
                crate::close::request_tab_at(&window, index);
            }
            return;
        }
        if moving_plus_only {
            // During a rapid pointer-close series the plus crosses the previous close
            // target. Do not reinterpret the user's second close click as New Tab merely
            // because the animated control passed under the stationary pointer. Keep
            // the series armed as well: another click can arrive before the next frame.
            self.update_hover_at(point);
            return;
        }
        self.finish_pointer_close_series();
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
                if !self.ivars().new_tab_enabled.get() {
                    return;
                }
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

    pub(super) fn mouse_dragged_inner(&self, event: &NSEvent) {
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
            self.begin_drag_elevation(drag.source);
        }
        let previous_x = drag.current.x;
        drag.current = point;
        let strip = self.ivars().layout.borrow().strip_rect();
        if should_detach_tab(
            point,
            strip,
            self.bounds().size.width,
            DETACH_DISTANCE * crate::settings_ui::zoom(),
        ) {
            // AppKit uses the initiating mouse-down location to keep the drag image at
            // the original grab offset. A mouseDragged event would make the native ghost
            // jump when the pointer crosses the tear-off threshold.
            let drag_event = self
                .ivars()
                .drag_mouse_down
                .borrow_mut()
                .take()
                .unwrap_or_else(|| event.retain());
            self.ivars().drag.set(None);
            self.clear_drag_elevation();
            self.reset_drag_slides();
            self.reset_hover_animation();
            let _ = self.begin_native_tab_drag(&drag_event, drag.source);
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
        let target_changed = next_target != drag.target;
        if target_changed {
            drag.target = next_target;
        }
        // Publish the pointer position before any consumer derives the ghost or neighbour
        // frames from it. In particular, Reduced Motion settles slide offsets immediately,
        // so there may be no later animation tick to repair a stale first-drag snapshot.
        self.ivars().drag.set(Some(drag));
        if target_changed {
            self.aim_drag_slides(drag.source, drag.target);
        }
        // The ghost keeps following the pointer after the insertion target has settled.
        // AX and status visibility must therefore follow every drag event, not only target
        // transitions.
        self.sync_accessibility_frames();
        self.sync_status_animation();
        self.arm_animation_timer();
        self.invalidate();
    }

    pub(super) fn mouse_up_inner(&self, event: &NSEvent) {
        self.ivars().drag_mouse_down.borrow_mut().take();
        let Some(drag) = self.ivars().drag.take() else {
            return;
        };
        self.reset_drag_edge_scroll();
        if drag.active
            && let Some(window) = self.window()
        {
            self.release_drag_elevation();
            self.capture_release_structure_seed(drag);
            let insertion = if drag.target > drag.source {
                drag.target + 1
            } else {
                drag.target
            };
            if !crate::window_background::reorder_tab(&window, drag.source, insertion) {
                // An unchanged slot is still a real release: the lifted ghost and any
                // partially shifted neighbours must settle back from their presented
                // stable-ID positions rather than disappearing in one frame.
                self.settle_release_structure_seed();
            }
        }
        self.reset_drag_slides();
        self.update_hover(event);
        self.invalidate();
    }

    pub(super) fn scroll_wheel_inner(&self, event: &NSEvent) {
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
            self.sync_status_animation();
            self.invalidate();
        }
    }

    pub(super) fn prepare_drag_slides(&self) {
        let count = self.ivars().layout.borrow().tabs().len();
        let mut slides = self.ivars().drag_slides.borrow_mut();
        slides.clear();
        slides.resize(count, Slide::REST);
    }

    pub(super) fn aim_drag_slides(&self, source: usize, target: usize) {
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

    /// Captures exactly what was painted just before a pointer release. Controller sync maps
    /// these stable IDs onto the reordered layout, so release continues from the ghost and
    /// neighbor positions rather than snapping them to their old target slots first.
    fn capture_release_structure_seed(&self, drag: DragState) {
        let now = Instant::now();
        let ids = self.ivars().tab_ids.borrow().clone();
        let layout = self.ivars().layout.borrow();
        let Some(source) = layout.tabs().get(drag.source) else {
            return;
        };
        let strip = layout.strip_rect();
        let ghost_x = (drag.current.x - drag.grab_offset_x)
            .clamp(strip.x, (strip.right() - source.rect.width).max(strip.x));
        let slides = self.ivars().drag_slides.borrow();
        let structure_slides = self.ivars().structure_slides.borrow();
        let positions = layout
            .tabs()
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                if index == drag.source {
                    ghost_x
                } else {
                    tab.rect.x
                        + structure_slides
                            .get(index)
                            .map_or(0.0, |slide| slide.advance_over(now, STRUCTURE_SLIDE).value)
                        + slides
                            .get(index)
                            .map_or(0.0, |slide| slide.advance(now).value)
                }
            })
            .collect();
        *self.ivars().release_structure_seed.borrow_mut() =
            Some(ReleaseStructureSeed { ids, positions });
    }

    pub(super) fn reset_drag_slides(&self) {
        self.ivars().drag_slides.borrow_mut().clear();
        self.reset_drag_edge_scroll();
        self.sync_accessibility_frames();
        self.sync_status_animation();
        self.stop_animation_timer_if_idle();
    }

    pub(super) fn right_mouse_down_inner(&self, event: &NSEvent) {
        let TabHit::Tab(index) = self.hit(event) else {
            return;
        };
        if let Some(menu) = self.tab_context_menu(index) {
            NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
        }
    }

    pub(super) fn select_tab(&self, index: usize) {
        if let Some(window) = self.window() {
            let _ = crate::window_background::select_tab(&window, index);
        }
    }

    pub(super) fn update_hover(&self, event: &NSEvent) {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        self.update_hover_at(point);
    }

    pub(super) fn update_hover_at(&self, point: NSPoint) {
        let settings_hovered = NSPointInRect(
            point,
            settings_hit_rect(self.bounds(), crate::settings_ui::zoom()),
        );
        let hit = if settings_hovered {
            TabHit::None
        } else {
            self.hit_at(point)
        };
        let hovered = match hit {
            TabHit::Tab(index) => Some(index),
            _ => None,
        };
        let plus_hovered = hit == TabHit::Plus && self.ivars().new_tab_enabled.get();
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
            let control_duration = if self.ivars().reduce_motion.get() {
                Duration::ZERO
            } else {
                CONTROL_HOVER_FADE
            };
            self.ivars()
                .plus_hover_fade
                .set(self.ivars().plus_hover_fade.get().aim(
                    if plus_hovered { 1.0 } else { 0.0 },
                    now,
                    control_duration,
                ));
            self.ivars()
                .overview_hover_fade
                .set(self.ivars().overview_hover_fade.get().aim(
                    if overview_hovered { 1.0 } else { 0.0 },
                    now,
                    control_duration,
                ));
            self.ivars()
                .settings_hover_fade
                .set(self.ivars().settings_hover_fade.get().aim(
                    if settings_hovered { 1.0 } else { 0.0 },
                    now,
                    if self.ivars().reduce_motion.get() {
                        Duration::ZERO
                    } else {
                        TAB_HOVER_FADE
                    },
                ));
            self.arm_animation_timer();
            self.invalidate();
        }
    }

    pub(super) fn refresh_stationary_pointer_close_hover(&self) {
        if self.ivars().pointer_close_width.get().is_none() {
            return;
        }
        let Some(window) = self.window() else {
            return;
        };
        let point = self.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
        self.update_hover_at(point);
    }

    pub(super) fn clear_hover(&self) {
        let previous_hovered = self.ivars().hovered.take();
        let tab_changed = previous_hovered.is_some();
        let close_changed = self.ivars().close_hovered.replace(false);
        let plus_changed = self.ivars().plus_hovered.replace(false);
        let overview_changed = self.ivars().overview_hovered.replace(false);
        let settings_changed = self.ivars().settings_hovered.replace(false);
        if tab_changed || close_changed || plus_changed || overview_changed || settings_changed {
            self.aim_hover_fades(previous_hovered, None, false);
            let now = Instant::now();
            let control_duration = if self.ivars().reduce_motion.get() {
                Duration::ZERO
            } else {
                CONTROL_HOVER_FADE
            };
            self.ivars()
                .plus_hover_fade
                .set(
                    self.ivars()
                        .plus_hover_fade
                        .get()
                        .aim(0.0, now, control_duration),
                );
            self.ivars()
                .overview_hover_fade
                .set(
                    self.ivars()
                        .overview_hover_fade
                        .get()
                        .aim(0.0, now, control_duration),
                );
            self.ivars()
                .settings_hover_fade
                .set(self.ivars().settings_hover_fade.get().aim(
                    0.0,
                    now,
                    if self.ivars().reduce_motion.get() {
                        Duration::ZERO
                    } else {
                        TAB_HOVER_FADE
                    },
                ));
            self.arm_animation_timer();
            self.invalidate();
        }
    }

    pub(super) fn finish_pointer_close_series(&self) {
        if self.ivars().pointer_close_width.take().is_none() {
            return;
        }
        let Some(window) = self.window() else {
            return;
        };
        let anchor = self.scroll_anchor();
        self.rebuild_layout_geometry(&window, false, anchor);
        self.reset_tab_structure_animation();
        self.invalidate();
    }

    pub(super) fn close_rect_at(&self, index: usize) -> Option<NSRect> {
        Some(close_rect(
            self.rendered_tab_rect(index)?,
            crate::settings_ui::zoom(),
        ))
    }

    pub(super) fn with_pressed_control(&self, control: ControlKind, action: impl FnOnce()) {
        self.ivars().pressed_control.set(Some(control));
        self.invalidate();
        self.displayIfNeeded();
        action();
        self.ivars().pressed_control.set(None);
        self.invalidate();
    }
}
