//! Protocol-driven tab status indicators.
//!
//! One display-synchronised link is shared by every animated badge or indeterminate
//! progress bar in a window and exists only while motion is visible (plus one deferred
//! cleanup tick for an expired visible success). Determinate progress, static failures and
//! idle tabs cost no display link, no process polling and no per-frame allocation.

use super::*;

pub(super) const SUCCESS_LIFETIME: Duration = crate::tab_controller::TAB_SUCCESS_LIFETIME;
pub(super) const SUCCESS_FADE: Duration = Duration::from_millis(400);
const PULSE_PERIOD_SECONDS: f64 = 1.4;
pub(super) const PROGRESS_BOUNCE_PERIOD_SECONDS: f64 = 2.4;
const PROGRESS_SEGMENT_FRACTION: f64 = 0.25;

#[inline]
fn success_deadline(status: crate::tab_controller::TabActivityPresentation) -> Instant {
    status
        .success_deadline
        .unwrap_or(status.changed_at + SUCCESS_LIFETIME)
}

#[inline]
fn success_fade_start(status: crate::tab_controller::TabActivityPresentation) -> Instant {
    success_deadline(status)
        .checked_sub(SUCCESS_FADE)
        .unwrap_or_else(|| success_deadline(status))
}

#[derive(Clone, Copy)]
pub(super) struct BadgeVisual {
    pub(super) core_alpha: f64,
    pub(super) halo_alpha: f64,
    pub(super) halo_scale: f64,
}

#[derive(Clone, Copy)]
pub(super) struct ProgressVisual {
    pub(super) start_fraction: f64,
    pub(super) width_fraction: f64,
}

fn progress_is_indeterminate(report: mt_core::ProgressReport) -> bool {
    match report.state {
        mt_core::ProgressState::Indeterminate => true,
        mt_core::ProgressState::Pause => false,
        mt_core::ProgressState::Set | mt_core::ProgressState::Error => report.progress.is_none(),
    }
}

pub(super) fn progress_visual(
    status: crate::tab_controller::TabActivityPresentation,
    now: Instant,
    reduce_motion: bool,
) -> Option<ProgressVisual> {
    let mt_gpu::TabActivity::Progress(report) = status.activity else {
        return None;
    };
    if !progress_is_indeterminate(report) {
        let progress = match (report.state, report.progress) {
            (_, Some(progress)) => progress,
            // Ghostty presents an unknown paused value as a fully held bar. Unknown
            // Set/Error values take the indeterminate branch above instead.
            (mt_core::ProgressState::Pause, None) => 100,
            (_, None) => 0,
        };
        return Some(ProgressVisual {
            start_fraction: 0.0,
            width_fraction: f64::from(progress) / 100.0,
        });
    }
    let position = if reduce_motion {
        0.5
    } else {
        let elapsed = now
            .saturating_duration_since(status.changed_at)
            .as_secs_f64();
        0.5 - 0.5 * (std::f64::consts::TAU * elapsed / PROGRESS_BOUNCE_PERIOD_SECONDS).cos()
    };
    Some(ProgressVisual {
        start_fraction: position * (1.0 - PROGRESS_SEGMENT_FRACTION),
        width_fraction: PROGRESS_SEGMENT_FRACTION,
    })
}

pub(super) fn badge_visual(
    status: crate::tab_controller::TabActivityPresentation,
    now: Instant,
    reduce_motion: bool,
) -> Option<BadgeVisual> {
    match status.activity {
        mt_gpu::TabActivity::Idle => None,
        mt_gpu::TabActivity::Failed => Some(BadgeVisual {
            core_alpha: 1.0,
            halo_alpha: 0.0,
            halo_scale: 1.0,
        }),
        mt_gpu::TabActivity::Progress(_) => None,
        mt_gpu::TabActivity::Succeeded => {
            let deadline = success_deadline(status);
            if now >= deadline {
                return None;
            }
            let fade_start = success_fade_start(status);
            let alpha = if now <= fade_start {
                1.0
            } else {
                deadline.saturating_duration_since(now).as_secs_f64()
                    / deadline
                        .saturating_duration_since(fade_start)
                        .as_secs_f64()
                        .max(f64::EPSILON)
            };
            Some(BadgeVisual {
                core_alpha: alpha.clamp(0.0, 1.0),
                halo_alpha: 0.0,
                halo_scale: 1.0,
            })
        }
        mt_gpu::TabActivity::Running if reduce_motion => Some(BadgeVisual {
            core_alpha: 0.9,
            halo_alpha: 0.0,
            halo_scale: 1.0,
        }),
        mt_gpu::TabActivity::Running => {
            let elapsed = now
                .saturating_duration_since(status.changed_at)
                .as_secs_f64();
            let wave = 0.5 - 0.5 * (std::f64::consts::TAU * elapsed / PULSE_PERIOD_SECONDS).cos();
            Some(BadgeVisual {
                core_alpha: 0.62 + 0.38 * wave,
                halo_alpha: 0.08 + 0.16 * wave,
                halo_scale: 1.45 + 0.35 * wave,
            })
        }
    }
}

pub(super) fn status_badge_rect(tab: NSRect, zoom: f64, scale: f64) -> NSRect {
    let size = TAB_STATUS_DOT_WIDTH * zoom * scale;
    let centre = NSPoint::new(
        tab.origin.x + TAB_PADDING * zoom + TAB_STATUS_DOT_WIDTH * zoom / 2.0,
        tab.origin.y + tab.size.height / 2.0,
    );
    NSRect::new(
        NSPoint::new(centre.x - size / 2.0, centre.y - size / 2.0),
        objc2_foundation::NSSize::new(size, size),
    )
}

pub(super) fn internal_drag_ghost_frame(
    source: mt_gpu::tab_layout::Rect,
    strip: mt_gpu::tab_layout::Rect,
    pointer_x: f64,
    grab_offset_x: f64,
    elevation: f64,
) -> NSRect {
    let max_x = (strip.right() - source.width).max(strip.x);
    let ghost_x = (pointer_x - grab_offset_x).clamp(strip.x, max_x);
    NSRect::new(
        NSPoint::new(ghost_x, source.y + elevation),
        objc2_foundation::NSSize::new(source.width, source.height),
    )
}

pub(super) fn status_rect_visible_in_strip(rect: NSRect, strip: mt_gpu::tab_layout::Rect) -> bool {
    rect.origin.x < strip.right()
        && rect.origin.x + rect.size.width > strip.x
        && rect.origin.y < strip.bottom()
        && rect.origin.y + rect.size.height > strip.y
}

pub(super) fn status_indicator_rect(
    tab: NSRect,
    activity: mt_gpu::TabActivity,
    zoom: f64,
) -> NSRect {
    match activity {
        mt_gpu::TabActivity::Progress(_) => tab_progress_rect(tab, zoom),
        _ => status_badge_rect(tab, zoom, 2.2),
    }
}

#[inline]
pub(super) fn status_is_animated(
    status: crate::tab_controller::TabActivityPresentation,
    now: Instant,
    reduce_motion: bool,
) -> bool {
    match status.activity {
        mt_gpu::TabActivity::Running => !reduce_motion,
        mt_gpu::TabActivity::Succeeded => {
            !reduce_motion && now >= success_fade_start(status) && now < success_deadline(status)
        }
        mt_gpu::TabActivity::Progress(report) => {
            progress_is_indeterminate(report) && !reduce_motion
        }
        mt_gpu::TabActivity::Idle | mt_gpu::TabActivity::Failed => false,
    }
}

#[inline]
pub(super) fn status_success_expired(
    status: crate::tab_controller::TabActivityPresentation,
    now: Instant,
) -> bool {
    status
        .success_deadline
        .is_some_and(|deadline| now >= deadline)
}

impl TabHeaderView {
    pub(super) fn internal_drag_ghost_rect(
        &self,
        layout: &TabLayout,
        source_index: usize,
    ) -> Option<NSRect> {
        let drag = self
            .ivars()
            .drag
            .get()
            .filter(|drag| drag.active && drag.source == source_index)?;
        let source = layout.tabs().get(source_index)?;
        let strip = layout.strip_rect();
        let elevation = self
            .ivars()
            .tab_ids
            .borrow()
            .get(source_index)
            .map_or(0.0, |id| self.drag_elevation_for(*id));
        Some(internal_drag_ghost_frame(
            source.rect,
            strip,
            drag.current.x,
            drag.grab_offset_x,
            elevation,
        ))
    }

    fn status_tab_visible(
        &self,
        layout: &TabLayout,
        index: usize,
        status: crate::tab_controller::TabActivityPresentation,
        zoom: f64,
    ) -> bool {
        let strip = layout.strip_rect();
        self.rendered_tab_rect(index).is_some_and(|tab| {
            let indicator = status_indicator_rect(tab, status.activity, zoom);
            status_rect_visible_in_strip(indicator, strip)
                || self
                    .internal_drag_ghost_rect(layout, index)
                    .map(|ghost| status_indicator_rect(ghost, status.activity, zoom))
                    .is_some_and(|rect| status_rect_visible_in_strip(rect, strip))
        })
    }

    fn status_surface_visible(&self) -> bool {
        #[cfg(debug_assertions)]
        if let Some(visible) = self.ivars().status_surface_visible_override.get() {
            return visible;
        }
        !self.isHiddenOrHasHiddenAncestor()
            && self.window().is_some_and(|window| {
                window
                    .occlusionState()
                    .contains(NSWindowOcclusionState::Visible)
            })
    }

    pub(super) fn invalidate_changed_status_indicators(&self) {
        let layout = self.ivars().layout.borrow();
        let changed = self.ivars().changed_activity_indices.borrow();
        for index in changed.iter().copied() {
            if let Some(tab) = self.rendered_tab_rect(index) {
                self.setNeedsDisplayInRect(tab);
            }
            if let Some(ghost) = self.internal_drag_ghost_rect(&layout, index) {
                self.setNeedsDisplayInRect(ghost);
            }
        }
    }

    fn status_animation_active_on_surface(&self, now: Instant, surface_visible: bool) -> bool {
        if !surface_visible {
            return false;
        }
        let reduce_motion = self.ivars().reduce_motion.get();
        let zoom = crate::settings_ui::zoom();
        let layout = self.ivars().layout.borrow();
        self.ivars()
            .tab_activities
            .borrow()
            .iter()
            .enumerate()
            .any(|(index, status)| {
                (status_is_animated(*status, now, reduce_motion)
                    || status_success_expired(*status, now))
                    && self.status_tab_visible(&layout, index, *status, zoom)
            })
    }

    fn next_status_wake_on_surface(&self, now: Instant, surface_visible: bool) -> Option<Duration> {
        if !surface_visible {
            return None;
        }
        let reduce_motion = self.ivars().reduce_motion.get();
        let zoom = crate::settings_ui::zoom();
        let layout = self.ivars().layout.borrow();
        self.ivars()
            .tab_activities
            .borrow()
            .iter()
            .enumerate()
            .filter(|(index, status)| self.status_tab_visible(&layout, *index, **status, zoom))
            .filter_map(|(_, status)| {
                let deadline = status.success_deadline?;
                let wake = if status.activity == mt_gpu::TabActivity::Succeeded && !reduce_motion {
                    success_fade_start(*status)
                } else {
                    deadline
                };
                (wake > now).then_some(wake.saturating_duration_since(now))
            })
            .min()
    }

    pub(super) fn sync_status_animation_on_surface(&self, surface_visible: bool) {
        let now = Instant::now();
        if self.status_animation_active_on_surface(now, surface_visible) {
            self.cancel_status_wake_timer();
            self.arm_status_display_link();
        } else {
            self.stop_status_display_link();
            if let Some(delay) = self.next_status_wake_on_surface(now, surface_visible) {
                self.arm_status_wake_timer(delay);
            } else {
                self.cancel_status_wake_timer();
            }
        }
    }

    pub(crate) fn sync_status_animation(&self) {
        // This method is called while `controller_changed` may still hold an immutable
        // RefCell borrow of the tab model. Never mutate that model synchronously here.
        // An already-expired visible deadline counts as pending work above and arms one
        // display-link tick; `advance_status_animation` performs cleanup after the borrow
        // ends.
        self.sync_status_animation_on_surface(self.status_surface_visible());
    }

    fn arm_status_display_link(&self) {
        if self.ivars().status_display_link.borrow().is_some() {
            return;
        }
        // `NSView`'s display link follows the view across screens and delivers callbacks
        // aligned to the cadence AppKit selects for that display. A fixed 15 Hz timer made
        // the continuous bounce visibly step, while a fixed 60/120 Hz timer would still
        // drift against vsync or overschedule a slower panel. The link is retained only
        // while visible motion needs frames.
        let link = unsafe { self.displayLinkWithTarget_selector(self, sel!(tickStatusAnimation:)) };
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
        *self.ivars().status_display_link.borrow_mut() = Some(link);
        #[cfg(debug_assertions)]
        self.ivars().status_display_link_arms.set(
            self.ivars()
                .status_display_link_arms
                .get()
                .saturating_add(1),
        );
    }

    fn arm_status_wake_timer(&self, delay: Duration) {
        let seconds = delay.as_secs_f64().max(0.000_1);
        if let Some(timer) = self.ivars().status_wake_timer.borrow().as_ref() {
            let remaining = timer.fireDate().timeIntervalSinceNow().max(0.0);
            if remaining <= seconds + 0.001 {
                return;
            }
            timer.setFireDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
            return;
        }
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                seconds,
                self,
                sel!(wakeStatusFade:),
                None,
                false,
            )
        };
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        *self.ivars().status_wake_timer.borrow_mut() = Some(timer);
    }

    pub(super) fn advance_status_animation(&self) {
        let now = Instant::now();
        if self.invalidate_status_badges(now)
            && let Some(window) = self.window()
        {
            crate::window_background::expire_succeeded_tab_activities(
                &window,
                now,
                SUCCESS_LIFETIME,
            );
        }
        self.sync_status_animation();
    }

    fn invalidate_status_badges(&self, now: Instant) -> bool {
        let zoom = crate::settings_ui::zoom();
        let reduce_motion = self.ivars().reduce_motion.get();
        let layout = self.ivars().layout.borrow();
        let activities = self.ivars().tab_activities.borrow();
        let mut expired_success = false;
        for (index, status) in activities.iter().enumerate() {
            let animated = status_is_animated(*status, now, reduce_motion);
            let expired = status_success_expired(*status, now);
            if !animated && !expired {
                continue;
            }
            if !self.status_tab_visible(&layout, index, *status, zoom) {
                continue;
            }
            // This deadline also represents a success masked by a higher-priority split
            // state. Expire it while that tab is visible so stopping the masking work can
            // never reveal a completion from minutes ago.
            expired_success |= expired;
            let ghost = self.internal_drag_ghost_rect(&layout, index);
            if matches!(status.activity, mt_gpu::TabActivity::Progress(_)) {
                if animated && let Some(rect) = self.rendered_tab_rect(index) {
                    self.setNeedsDisplayInRect(tab_progress_rect(rect, zoom));
                    if let Some(ghost) = ghost {
                        self.setNeedsDisplayInRect(tab_progress_rect(ghost, zoom));
                    }
                }
                continue;
            }
            let success = status.activity == mt_gpu::TabActivity::Succeeded;
            if !success && !animated {
                continue;
            }
            if let Some(rect) = self.rendered_tab_rect(index) {
                self.setNeedsDisplayInRect(status_badge_rect(rect, zoom, 2.2));
                if let Some(ghost) = ghost {
                    self.setNeedsDisplayInRect(status_badge_rect(ghost, zoom, 2.2));
                }
            }
        }
        expired_success
    }

    fn stop_status_display_link(&self) {
        if let Some(link) = self.ivars().status_display_link.borrow_mut().take() {
            link.invalidate();
        }
    }

    fn cancel_status_wake_timer(&self) {
        if let Some(timer) = self.ivars().status_wake_timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    pub(crate) fn stop_status_animation(&self) {
        self.stop_status_display_link();
        self.cancel_status_wake_timer();
    }
}

pub(super) fn tab_progress_rect(tab: NSRect, zoom: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(tab.origin.x, tab.origin.y + tab.size.height - 2.0 * zoom),
        objc2_foundation::NSSize::new(tab.size.width, 2.0 * zoom),
    )
}
