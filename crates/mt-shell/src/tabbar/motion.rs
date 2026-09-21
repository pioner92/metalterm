//! Finite hover, selection and edge-scroll animation, and the timer that exists only while one runs.

use super::*;

pub(super) fn close_fade_after_tab_change(
    previous: Option<usize>,
    current: Option<usize>,
    fade: Fade,
) -> Fade {
    if previous == current { fade } else { Fade::OFF }
}

pub(super) fn aim_tab_fades(
    fades: &mut [Fade],
    hovered: Option<usize>,
    now: Instant,
    duration: Duration,
) {
    for (index, fade) in fades.iter_mut().enumerate() {
        *fade = fade.aim(
            if hovered == Some(index) { 1.0 } else { 0.0 },
            now,
            duration,
        );
    }
}

impl TabHeaderView {
    pub(super) fn aim_hover_fades(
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

    pub(super) fn begin_selection_transition(&self, from: Option<usize>, to: Option<usize>) {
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

    pub(super) fn selection_alpha(&self, index: usize) -> f64 {
        self.selection_alpha_with_fallback(index, self.ivars().selected.get())
    }

    pub(super) fn selection_alpha_with_fallback(
        &self,
        index: usize,
        fallback: Option<usize>,
    ) -> f64 {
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

    pub(super) fn reset_selection_animation(&self) {
        let ivars = self.ivars();
        ivars.selection_from.set(None);
        ivars.selection_to.set(None);
        ivars.selection_from_start.set(0.0);
        ivars.selection_to_start.set(0.0);
        ivars.selection_fade.set(Fade::OFF);
    }

    pub(super) fn arm_animation_timer(&self) {
        let ivars = self.ivars();
        let active = self.hover_animation_active()
            || ivars.close_target_fade.get().active()
            || ivars.plus_hover_fade.get().active()
            || ivars.overview_hover_fade.get().active()
            || ivars.settings_hover_fade.get().active()
            || ivars.selection_fade.get().active()
            || ivars
                .external_drop_marker
                .get()
                .is_some_and(DropMarker::active)
            || ivars
                .drag_elevation
                .get()
                .is_some_and(|elevation| elevation.slide.active())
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

    pub(super) fn advance_interaction_animations(&self) {
        let ivars = self.ivars();
        let geometry_was_active = self.geometry_animation_active();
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
            .set(ivars.plus_hover_fade.get().advance(now, CONTROL_HOVER_FADE));
        ivars.overview_hover_fade.set(
            ivars
                .overview_hover_fade
                .get()
                .advance(now, CONTROL_HOVER_FADE),
        );
        ivars
            .settings_hover_fade
            .set(ivars.settings_hover_fade.get().advance(now, TAB_HOVER_FADE));
        self.advance_structure_animations(now);
        if let Some(mut elevation) = ivars.drag_elevation.get() {
            elevation.slide = elevation.slide.advance(now);
            if elevation.slide.target == 0.0 && !elevation.slide.active() {
                ivars.drag_elevation.set(None);
            } else {
                ivars.drag_elevation.set(Some(elevation));
            }
        }
        if let Some(mut marker) = ivars.external_drop_marker.get() {
            marker.x_slide = marker.x_slide.advance(now);
            marker.fade = marker.fade.advance(now, DROP_MARKER_FADE);
            if marker.fade.value == 0.0 && !marker.active() {
                ivars.external_drop_marker.set(None);
            } else {
                ivars.external_drop_marker.set(Some(marker));
            }
        }
        // AppKit emits no mouseMoved event while a survivor tab animates under a
        // stationary close pointer. Keep the next close target live frame by frame.
        self.refresh_stationary_pointer_close_hover();
        self.advance_drag_autoscroll();
        for slide in ivars.drag_slides.borrow_mut().iter_mut() {
            *slide = slide.advance(now);
        }
        if geometry_was_active {
            self.sync_accessibility_frames();
            // Presented tab geometry can reveal the only animated status without a new
            // activity revision. Reconcile its independent display-synchronised layers
            // before the interaction clock is allowed to stop at the settled drag target.
            self.sync_status_animation();
        }
        let active = self.hover_animation_active()
            || ivars.close_target_fade.get().active()
            || ivars.plus_hover_fade.get().active()
            || ivars.overview_hover_fade.get().active()
            || ivars.settings_hover_fade.get().active()
            || ivars.selection_fade.get().active()
            || ivars
                .external_drop_marker
                .get()
                .is_some_and(DropMarker::active)
            || ivars
                .drag_elevation
                .get()
                .is_some_and(|elevation| elevation.slide.active())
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

    pub(super) fn geometry_animation_active(&self) -> bool {
        let ivars = self.ivars();
        ivars.plus_slide.get().active()
            || ivars.overview_visibility_fade.get().active()
            || ivars
                .structure_slides
                .borrow()
                .iter()
                .any(|slide| slide.active())
            || ivars
                .structure_width_slides
                .borrow()
                .iter()
                .any(|slide| slide.active())
            || ivars
                .drag_slides
                .borrow()
                .iter()
                .any(|slide| slide.active())
            || ivars
                .drag_elevation
                .get()
                .is_some_and(|elevation| elevation.slide.active())
    }

    pub(super) fn reset_hover_animation(&self) {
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

    pub(super) fn advance_hover_animations(&self, now: Instant) {
        for fade in self.ivars().tab_hover_fades.borrow_mut().iter_mut() {
            *fade = fade.advance(now, TAB_HOVER_FADE);
        }
        for fade in self.ivars().cross_fades.borrow_mut().iter_mut() {
            *fade = fade.advance(now, CLOSE_FADE);
        }
    }

    pub(super) fn hover_animation_active(&self) -> bool {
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

    pub(super) fn stop_animation_timer_if_idle(&self) {
        let ivars = self.ivars();
        if !self.hover_animation_active()
            && !ivars.close_target_fade.get().active()
            && !ivars.plus_hover_fade.get().active()
            && !ivars.overview_hover_fade.get().active()
            && !ivars.settings_hover_fade.get().active()
            && !ivars.selection_fade.get().active()
            && !ivars
                .external_drop_marker
                .get()
                .is_some_and(DropMarker::active)
            && !ivars
                .drag_elevation
                .get()
                .is_some_and(|elevation| elevation.slide.active())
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
    pub(super) fn drag_autoscroll_active(&self) -> bool {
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

    pub(super) fn reset_drag_edge_scroll(&self) {
        self.ivars().drag_edge_direction.set(0);
        self.ivars().drag_edge_started.set(None);
        self.ivars().drag_edge_last_tick.set(None);
    }

    pub(super) fn begin_drag_elevation(&self, source: usize) {
        let Some(id) = self.ivars().tab_ids.borrow().get(source).copied() else {
            return;
        };
        let target = -2.0 * crate::settings_ui::zoom();
        let now = Instant::now();
        let slide = if self.ivars().reduce_motion.get() {
            Slide {
                value: target,
                from: target,
                target,
                started: None,
            }
        } else {
            Slide::REST.aim(target, now)
        };
        self.ivars()
            .drag_elevation
            .set(Some(DragElevation { id, slide }));
        self.arm_animation_timer();
    }

    pub(super) fn release_drag_elevation(&self) {
        let Some(mut elevation) = self.ivars().drag_elevation.get() else {
            return;
        };
        if self.ivars().reduce_motion.get() {
            self.ivars().drag_elevation.set(None);
            return;
        }
        elevation.slide = elevation.slide.aim(0.0, Instant::now());
        if elevation.slide.active() {
            self.ivars().drag_elevation.set(Some(elevation));
            self.arm_animation_timer();
        } else {
            self.ivars().drag_elevation.set(None);
        }
    }

    pub(super) fn clear_drag_elevation(&self) {
        self.ivars().drag_elevation.set(None);
        self.stop_animation_timer_if_idle();
    }

    pub(super) fn drag_elevation_for(&self, id: TabId) -> f64 {
        self.ivars()
            .drag_elevation
            .get()
            .filter(|elevation| elevation.id == id)
            .map_or(0.0, |elevation| elevation.slide.value)
    }

    pub(super) fn drag_edge_scroll_step(&self, x: f64, now: Instant) -> f64 {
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
        let delta = {
            let mut layout = self.ivars().layout.borrow_mut();
            apply_drag_edge_scroll(&mut layout, x, crate::settings_ui::zoom(), held, dt)
        };
        if delta != 0.0 {
            self.sync_status_animation();
        }
        delta
    }

    pub(super) fn advance_drag_autoscroll(&self) {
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
        let target_changed = next_target != drag.target;
        if target_changed {
            drag.target = next_target;
        }
        // Commit the scrolled pointer state before deriving ghost or shifted-neighbour
        // frames. This also makes immediate Reduced Motion offsets observable here.
        self.ivars().drag.set(Some(drag));
        if target_changed {
            self.aim_drag_slides(drag.source, drag.target);
        }
        self.sync_accessibility_frames();
        self.sync_status_animation();
    }

    pub(super) fn finish_all_motion(&self) {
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
        for slide in ivars.structure_width_slides.borrow_mut().iter_mut() {
            settle_slide(slide);
        }
        for slide in ivars.drag_slides.borrow_mut().iter_mut() {
            settle_slide(slide);
        }
        if let Some(mut elevation) = ivars.drag_elevation.get() {
            settle_slide(&mut elevation.slide);
            if elevation.slide.target == 0.0 || ivars.drag.get().is_none() {
                ivars.drag_elevation.set(None);
            } else {
                ivars.drag_elevation.set(Some(elevation));
            }
        }
        let mut plus_slide = ivars.plus_slide.get();
        settle_slide(&mut plus_slide);
        ivars.plus_slide.set(plus_slide);
        let mut overview_visibility = ivars.overview_visibility_fade.get();
        settle_fade(&mut overview_visibility);
        ivars.overview_visibility_fade.set(overview_visibility);
        ivars
            .external_drop_marker
            .set(ivars.external_drop_marker.get().and_then(|marker| {
                settle_drop_marker(marker, ivars.external_drop_insertion.get().is_some())
            }));
        self.reset_selection_animation();
        if let Some(timer) = ivars.animation_timer.borrow_mut().take() {
            timer.invalidate();
        }
        self.sync_accessibility_frames();
        self.sync_status_animation();
    }
}
