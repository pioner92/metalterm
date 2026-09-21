//! Protocol-driven tab status indicators.
//!
//! Continuous motion is owned by Core Animation layers, so pulse/bounce/fade interpolation
//! stays display-synchronised without a main-thread display-link callback or per-frame
//! `drawRect:` work. Determinate progress, static failures and idle tabs create no status
//! layers; one-shot timers only enter or retire the bounded success fade.

use super::*;

pub(super) const SUCCESS_LIFETIME: Duration = crate::tab_controller::TAB_SUCCESS_LIFETIME;
pub(super) const SUCCESS_FADE: Duration = Duration::from_millis(400);
const PULSE_PERIOD_SECONDS: f64 = 1.4;
pub(super) const PROGRESS_BOUNCE_PERIOD_SECONDS: f64 = 2.4;
const PROGRESS_SEGMENT_FRACTION: f64 = 0.25;
const STATUS_LAYER_Z: f64 = 1_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusAnimationIdentity {
    Running {
        started_at: Instant,
    },
    Progress {
        started_at: Instant,
        state: mt_core::ProgressState,
    },
    Success {
        deadline: Instant,
    },
}

pub(super) struct StatusAnimationLayer {
    id: TabId,
    identity: StatusAnimationIdentity,
    seen_generation: u64,
    style_revision: u64,
    host: Retained<CALayer>,
    foreground: Retained<CALayer>,
    background: Option<Retained<CALayer>>,
    progress_travel: f64,
    view_frame: NSRect,
    geometry: Option<StatusLayerGeometry>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StatusLayerGeometry {
    host_frame: [f64; 4],
    opacity: f64,
    z_position: f64,
    zoom: f64,
    contents_scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StatusLayerContainerGeometry {
    frame: [f64; 4],
    contents_scale: f64,
}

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

/// Maps one AppKit rect into the view's root backing layer.
///
/// AppKit applies the flipped view coordinate system at this one boundary. Descendant
/// layers inherit that orientation; setting `geometryFlipped` again, or inverting their
/// local y manually, mirrors lower progress bands onto the top edge.
pub(super) fn appkit_rect_in_root_layer(
    rect: NSRect,
    view_bounds: NSRect,
    root_geometry_flipped: bool,
) -> NSRect {
    let x = rect.origin.x - view_bounds.origin.x;
    let appkit_y = rect.origin.y - view_bounds.origin.y;
    let y = if root_geometry_flipped {
        appkit_y
    } else {
        view_bounds.size.height - appkit_y - rect.size.height
    };
    NSRect::new(NSPoint::new(x, y), rect.size)
}

pub(super) fn appkit_rect_in_inherited_layer(rect: NSRect, parent_view_rect: NSRect) -> NSRect {
    NSRect::new(
        NSPoint::new(
            rect.origin.x - parent_view_rect.origin.x,
            rect.origin.y - parent_view_rect.origin.y,
        ),
        rect.size,
    )
}

#[cfg(debug_assertions)]
pub(super) fn layer_rect_in_appkit(
    rect: NSRect,
    parent_view_rect: NSRect,
    parent_geometry_flipped: bool,
) -> NSRect {
    let y = if parent_geometry_flipped {
        rect.origin.y
    } else {
        parent_view_rect.size.height - rect.origin.y - rect.size.height
    };
    NSRect::new(
        NSPoint::new(
            parent_view_rect.origin.x + rect.origin.x,
            parent_view_rect.origin.y + y,
        ),
        rect.size,
    )
}

fn tab_layout_rect(rect: mt_gpu::tab_layout::Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        objc2_foundation::NSSize::new(rect.width, rect.height),
    )
}

#[inline]
pub(super) fn status_animation_identity(
    status: crate::tab_controller::TabActivityPresentation,
    now: Instant,
    reduce_motion: bool,
) -> Option<StatusAnimationIdentity> {
    if reduce_motion {
        return None;
    }
    match status.activity {
        mt_gpu::TabActivity::Running => Some(StatusAnimationIdentity::Running {
            started_at: status.changed_at,
        }),
        mt_gpu::TabActivity::Succeeded
            if now >= success_fade_start(status) && now < success_deadline(status) =>
        {
            Some(StatusAnimationIdentity::Success {
                deadline: success_deadline(status),
            })
        }
        mt_gpu::TabActivity::Progress(report) => {
            progress_is_indeterminate(report).then_some(StatusAnimationIdentity::Progress {
                started_at: status.changed_at,
                state: report.state,
            })
        }
        mt_gpu::TabActivity::Idle
        | mt_gpu::TabActivity::Succeeded
        | mt_gpu::TabActivity::Failed => None,
    }
}

#[inline]
pub(super) fn status_is_animated(
    status: crate::tab_controller::TabActivityPresentation,
    now: Instant,
    reduce_motion: bool,
) -> bool {
    status_animation_identity(status, now, reduce_motion).is_some()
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

#[derive(Clone, Copy)]
struct ScalarMotion<'a> {
    key: &'a str,
    key_path: &'a str,
    from: f32,
    to: f32,
    duration: f64,
    phase: f64,
    autoreverses: bool,
    repeats: bool,
    eased: bool,
}

fn add_scalar_animation(layer: &CALayer, motion: ScalarMotion<'_>) {
    let key_path = NSString::from_str(motion.key_path);
    let animation = CABasicAnimation::animationWithKeyPath(Some(&key_path));
    let from = NSNumber::new_f32(motion.from);
    let to = NSNumber::new_f32(motion.to);
    unsafe {
        animation.setFromValue(Some(&from));
        animation.setToValue(Some(&to));
    }
    animation.setDuration(motion.duration.max(0.000_1));
    animation.setAutoreverses(motion.autoreverses);
    if motion.repeats {
        animation.setRepeatCount(f32::INFINITY);
    }
    let timing = if motion.eased {
        CAMediaTimingFunction::functionWithControlPoints(0.42, 0.0, 0.58, 1.0)
    } else {
        CAMediaTimingFunction::functionWithControlPoints(0.0, 0.0, 1.0, 1.0)
    };
    animation.setTimingFunction(Some(&timing));
    let local_now = layer.convertTime_fromLayer(CACurrentMediaTime(), None);
    animation.setBeginTime(local_now - motion.phase.max(0.0));
    layer.addAnimation_forKey(&animation, Some(&NSString::from_str(motion.key)));
}

impl StatusAnimationLayer {
    fn new(
        id: TabId,
        identity: StatusAnimationIdentity,
        seen_generation: u64,
        parent: &CALayer,
    ) -> Self {
        let host = CALayer::new();
        let foreground = CALayer::new();
        let background = match identity {
            StatusAnimationIdentity::Success { .. } => None,
            StatusAnimationIdentity::Running { .. } | StatusAnimationIdentity::Progress { .. } => {
                Some(CALayer::new())
            }
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        host.setDoubleSided(false);
        foreground.setDoubleSided(false);
        if let Some(background) = background.as_ref() {
            background.setDoubleSided(false);
            host.addSublayer(background);
        }
        host.addSublayer(&foreground);
        parent.addSublayer(&host);
        CATransaction::commit();
        Self {
            id,
            identity,
            seen_generation,
            style_revision: u64::MAX,
            host,
            foreground,
            background,
            progress_travel: -1.0,
            view_frame: NSRect::new(NSPoint::ZERO, objc2_foundation::NSSize::new(0.0, 0.0)),
            geometry: None,
        }
    }

    fn configure_style(&mut self, palette: &Palette, revision: u64) {
        if self.style_revision == revision {
            return;
        }
        let colour = match self.identity {
            StatusAnimationIdentity::Running { .. } => &palette.accent,
            StatusAnimationIdentity::Success { .. } => &palette.status_ok,
            StatusAnimationIdentity::Progress { state, .. } => progress_colour(palette, state),
        };
        let colour = colour.CGColor();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.foreground.setBackgroundColor(Some(&colour));
        if let Some(background) = self.background.as_ref() {
            background.setBackgroundColor(Some(&colour));
        }
        CATransaction::commit();
        self.style_revision = revision;
    }

    fn configure_geometry(
        &mut self,
        view_frame: NSRect,
        strip: mt_gpu::tab_layout::Rect,
        opacity: f64,
        z_position: f64,
        zoom: f64,
        contents_scale: f64,
    ) -> (bool, bool) {
        let strip = tab_layout_rect(strip);
        let local = appkit_rect_in_inherited_layer(view_frame, strip);
        let geometry = StatusLayerGeometry {
            host_frame: [
                local.origin.x,
                local.origin.y,
                local.size.width,
                local.size.height,
            ],
            opacity: opacity.clamp(0.0, 1.0),
            z_position,
            zoom,
            contents_scale,
        };
        if self.geometry == Some(geometry) {
            // The container may have moved in view coordinates while preserving this
            // layer's local frame. Keep invalidation/probe coordinates current without
            // crossing into Core Animation for unchanged layer properties.
            self.view_frame = view_frame;
            return (false, false);
        }
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.host.setFrame(local);
        self.host.setOpacity(geometry.opacity as f32);
        self.host.setZPosition(z_position);
        self.host.setContentsScale(contents_scale);
        self.foreground.setContentsScale(contents_scale);
        if let Some(background) = self.background.as_ref() {
            background.setContentsScale(contents_scale);
        }

        let mut progress_geometry_changed = false;
        match self.identity {
            StatusAnimationIdentity::Progress { .. } => {
                let fill_width = view_frame.size.width * PROGRESS_SEGMENT_FRACTION;
                let fill = NSRect::new(
                    NSPoint::ZERO,
                    objc2_foundation::NSSize::new(fill_width, view_frame.size.height),
                );
                if let Some(track) = self.background.as_ref() {
                    track.setFrame(NSRect::new(NSPoint::ZERO, view_frame.size));
                    track.setOpacity(0.22);
                    track.setCornerRadius(0.0);
                }
                self.foreground.setFrame(fill);
                self.foreground.setOpacity(1.0);
                self.foreground.setCornerRadius(0.0);
                let travel = (view_frame.size.width - fill_width).max(0.0);
                progress_geometry_changed = (self.progress_travel - travel).abs() > f64::EPSILON;
                self.progress_travel = travel;
            }
            StatusAnimationIdentity::Running { .. } | StatusAnimationIdentity::Success { .. } => {
                let diameter = TAB_STATUS_DOT_WIDTH * zoom;
                let dot = NSRect::new(
                    NSPoint::new(
                        (view_frame.size.width - diameter) / 2.0,
                        (view_frame.size.height - diameter) / 2.0,
                    ),
                    objc2_foundation::NSSize::new(diameter, diameter),
                );
                self.foreground.setFrame(dot);
                self.foreground.setCornerRadius(diameter / 2.0);
                if let Some(halo) = self.background.as_ref() {
                    halo.setFrame(dot);
                    halo.setCornerRadius(diameter / 2.0);
                }
            }
        }
        CATransaction::commit();
        self.view_frame = view_frame;
        self.geometry = Some(geometry);
        (true, progress_geometry_changed)
    }

    fn install_motion(&self, now: Instant) {
        self.foreground.removeAllAnimations();
        if let Some(background) = self.background.as_ref() {
            background.removeAllAnimations();
        }
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        match self.identity {
            StatusAnimationIdentity::Running { started_at } => {
                self.foreground.setOpacity(0.62);
                let halo = self.background.as_ref().expect("running halo");
                halo.setOpacity(0.08);
                halo.setTransform(CATransform3D::new_scale(1.45, 1.45, 1.0));
                CATransaction::commit();
                let phase =
                    now.saturating_duration_since(started_at).as_secs_f64() % PULSE_PERIOD_SECONDS;
                let half_period = PULSE_PERIOD_SECONDS / 2.0;
                add_scalar_animation(
                    &self.foreground,
                    ScalarMotion {
                        key: "mt.status.core.opacity",
                        key_path: "opacity",
                        from: 0.62,
                        to: 1.0,
                        duration: half_period,
                        phase,
                        autoreverses: true,
                        repeats: true,
                        eased: true,
                    },
                );
                add_scalar_animation(
                    halo,
                    ScalarMotion {
                        key: "mt.status.halo.opacity",
                        key_path: "opacity",
                        from: 0.08,
                        to: 0.24,
                        duration: half_period,
                        phase,
                        autoreverses: true,
                        repeats: true,
                        eased: true,
                    },
                );
                add_scalar_animation(
                    halo,
                    ScalarMotion {
                        key: "mt.status.halo.scale",
                        key_path: "transform.scale",
                        from: 1.45,
                        to: 1.8,
                        duration: half_period,
                        phase,
                        autoreverses: true,
                        repeats: true,
                        eased: true,
                    },
                );
            }
            StatusAnimationIdentity::Progress { started_at, .. } => {
                self.foreground.setOpacity(1.0);
                if let Some(track) = self.background.as_ref() {
                    track.setOpacity(0.22);
                }
                CATransaction::commit();
                let phase = now.saturating_duration_since(started_at).as_secs_f64()
                    % PROGRESS_BOUNCE_PERIOD_SECONDS;
                let half_period = PROGRESS_BOUNCE_PERIOD_SECONDS / 2.0;
                let start = self.foreground.position().x as f32;
                add_scalar_animation(
                    &self.foreground,
                    ScalarMotion {
                        key: "mt.status.progress.position",
                        key_path: "position.x",
                        from: start,
                        to: (f64::from(start) + self.progress_travel) as f32,
                        duration: half_period,
                        phase,
                        autoreverses: true,
                        repeats: true,
                        eased: true,
                    },
                );
            }
            StatusAnimationIdentity::Success { deadline } => {
                self.foreground.setOpacity(0.0);
                CATransaction::commit();
                let remaining = deadline.saturating_duration_since(now).as_secs_f64();
                let alpha = (remaining / SUCCESS_FADE.as_secs_f64()).clamp(0.0, 1.0) as f32;
                add_scalar_animation(
                    &self.foreground,
                    ScalarMotion {
                        key: "mt.status.success.opacity",
                        key_path: "opacity",
                        from: alpha,
                        to: 0.0,
                        duration: remaining,
                        phase: 0.0,
                        autoreverses: false,
                        repeats: false,
                        eased: false,
                    },
                );
            }
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn animation_count(&self) -> usize {
        self.foreground.animationKeys().map_or(0, |keys| keys.len())
            + self
                .background
                .as_ref()
                .and_then(|layer| layer.animationKeys())
                .map_or(0, |keys| keys.len())
    }

    #[cfg(debug_assertions)]
    pub(super) fn belongs_to(&self, id: TabId) -> bool {
        self.id == id
    }

    #[cfg(debug_assertions)]
    pub(super) fn id_raw(&self) -> u64 {
        self.id.raw()
    }

    #[cfg(debug_assertions)]
    pub(super) fn view_frame(&self) -> NSRect {
        self.view_frame
    }

    #[cfg(debug_assertions)]
    pub(super) fn presentation_scalar(&self) -> f64 {
        let presentation = unsafe { self.foreground.presentationLayer() };
        let layer = presentation.as_deref().unwrap_or(&self.foreground);
        match self.identity {
            StatusAnimationIdentity::Progress { .. } => layer.position().x,
            StatusAnimationIdentity::Running { .. } | StatusAnimationIdentity::Success { .. } => {
                f64::from(layer.opacity())
            }
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn rendered_view_frame(&self, root: &CALayer, view_bounds: NSRect) -> NSRect {
        let root_rect = self
            .host
            .convertRect_toLayer(self.host.bounds(), Some(root));
        layer_rect_in_appkit(root_rect, view_bounds, root.isGeometryFlipped())
    }

    fn remove(&self) {
        self.foreground.removeAllAnimations();
        if let Some(background) = self.background.as_ref() {
            background.removeAllAnimations();
        }
        self.host.removeFromSuperlayer();
    }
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

    fn next_status_wake_on_surface(&self, now: Instant, surface_visible: bool) -> Option<Duration> {
        if !surface_visible {
            return None;
        }
        let reduce_motion = self.ivars().reduce_motion.get();
        let zoom = self.ivars().metrics_zoom.get();
        let layout = self.ivars().layout.borrow();
        self.ivars()
            .tab_activities
            .borrow()
            .iter()
            .enumerate()
            .filter_map(|(index, status)| {
                let deadline = if status.activity == mt_gpu::TabActivity::Succeeded {
                    success_deadline(*status)
                } else {
                    status.success_deadline?
                };
                if !self.status_tab_visible(&layout, index, *status, zoom) {
                    return None;
                }
                if deadline <= now {
                    return Some(Duration::ZERO);
                }
                let fade_start = success_fade_start(*status);
                let wake = if status.activity == mt_gpu::TabActivity::Succeeded
                    && !reduce_motion
                    && now < fade_start
                {
                    fade_start
                } else {
                    deadline
                };
                Some(wake.saturating_duration_since(now))
            })
            .min()
    }

    fn status_layer_container(&self) -> Option<Retained<CALayer>> {
        if let Some(container) = self.ivars().status_layer_container.borrow().as_ref() {
            return Some(container.clone());
        }
        let parent = self.layer()?;
        let container = CALayer::new();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        container.setDoubleSided(false);
        container.setMasksToBounds(true);
        container.setZPosition(STATUS_LAYER_Z);
        container.setHidden(true);
        parent.addSublayer(&container);
        CATransaction::commit();
        self.ivars().status_layer_container_geometry.set(None);
        self.ivars().status_layer_container_visible.set(false);
        *self.ivars().status_layer_container.borrow_mut() = Some(container.clone());
        Some(container)
    }

    fn status_container_frame(&self, strip: mt_gpu::tab_layout::Rect, root: &CALayer) -> NSRect {
        appkit_rect_in_root_layer(
            tab_layout_rect(strip),
            self.bounds(),
            root.isGeometryFlipped(),
        )
    }

    fn configure_status_layer_container(
        &self,
        container: &CALayer,
        root: &CALayer,
        strip: mt_gpu::tab_layout::Rect,
        contents_scale: f64,
    ) {
        let frame = self.status_container_frame(strip, root);
        let geometry = StatusLayerContainerGeometry {
            frame: [
                frame.origin.x,
                frame.origin.y,
                frame.size.width,
                frame.size.height,
            ],
            contents_scale,
        };
        let geometry_changed = self
            .ivars()
            .status_layer_container_geometry
            .replace(Some(geometry))
            != Some(geometry);
        let visibility_changed = !self.ivars().status_layer_container_visible.replace(true);
        if !geometry_changed && !visibility_changed {
            return;
        }
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        if geometry_changed {
            container.setFrame(frame);
            container.setContentsScale(contents_scale);
        }
        if visibility_changed {
            container.setHidden(false);
        }
        CATransaction::commit();
    }

    fn set_status_layer_container_visible(&self, visible: bool) {
        if self.ivars().status_layer_container_visible.replace(visible) == visible {
            return;
        }
        let Some(container) = self
            .ivars()
            .status_layer_container
            .borrow()
            .as_ref()
            .cloned()
        else {
            return;
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        container.setHidden(!visible);
        CATransaction::commit();
    }

    fn status_layer_geometry(
        &self,
        layout: &TabLayout,
        strip: mt_gpu::tab_layout::Rect,
        index: usize,
        status: crate::tab_controller::TabActivityPresentation,
        zoom: f64,
    ) -> Option<(NSRect, f64, f64)> {
        let ghost = self.internal_drag_ghost_rect(layout, index);
        let (tab, opacity, z_position) = if let Some(ghost) = ghost {
            (ghost, 1.0, 10_000.0 + index as f64)
        } else {
            let tab = self.rendered_tab_rect(index)?;
            let opacity = self
                .ivars()
                .structure_fades
                .borrow()
                .get(index)
                .map_or(1.0, |fade| fade.value);
            (tab, opacity, index as f64)
        };
        let indicator = status_indicator_rect(tab, status.activity, zoom);
        status_rect_visible_in_strip(indicator, strip).then_some((indicator, opacity, z_position))
    }

    fn sync_status_layers(&self, now: Instant, surface_visible: bool) {
        #[cfg(debug_assertions)]
        self.ivars()
            .status_layer_syncs
            .set(self.ivars().status_layer_syncs.get().saturating_add(1));
        let generation = self.ivars().status_layer_generation.get().wrapping_add(1);
        self.ivars().status_layer_generation.set(generation);
        if !surface_visible {
            let mut layers = self.ivars().status_layers.borrow_mut();
            for layer in layers.drain(..) {
                layer.remove();
            }
            self.set_status_layer_container_visible(false);
            return;
        }

        let reduce_motion = self.ivars().reduce_motion.get();
        let zoom = self.ivars().metrics_zoom.get();
        let has_status_container = self.ivars().status_layer_container.borrow().is_some();
        if !has_status_container && !self.wantsLayer() {
            let needs_compositor_backing = {
                let layout = self.ivars().layout.borrow();
                self.ivars()
                    .tab_activities
                    .borrow()
                    .iter()
                    .copied()
                    .enumerate()
                    .any(|(index, status)| {
                        status_animation_identity(status, now, reduce_motion).is_some()
                            && self.status_tab_visible(&layout, index, status, zoom)
                    })
            };
            if needs_compositor_backing {
                // Perform the AppKit mode switch with no model/layout RefCell borrow live. It may
                // establish the root backing layer synchronously, and drawing callbacks must be
                // free to observe the cached model without re-entrant borrow failures.
                self.setWantsLayer(true);
            }
        }
        let layout = self.ivars().layout.borrow();
        let strip = structure_clip_rect(layout.strip_rect(), self.ivars().plus_slide.get().value);
        let ids = self.ivars().tab_ids.borrow();
        let activities = self.ivars().tab_activities.borrow();
        let palette = self.ivars().palette.borrow();
        let style_revision = self.ivars().status_style_revision.get();
        let contents_scale = self
            .window()
            .map_or(1.0, |window| window.backingScaleFactor());
        let mut layers = self.ivars().status_layers.borrow_mut();
        let mut container: Option<Retained<CALayer>> = None;

        for (index, status) in activities.iter().copied().enumerate() {
            let Some(identity) = status_animation_identity(status, now, reduce_motion) else {
                continue;
            };
            let Some(id) = ids.get(index).copied() else {
                continue;
            };
            let Some((frame, opacity, z_position)) =
                self.status_layer_geometry(&layout, strip, index, status, zoom)
            else {
                continue;
            };
            let parent = match container.as_ref() {
                Some(container) => container.clone(),
                None => {
                    let Some(created) = self.status_layer_container() else {
                        continue;
                    };
                    let Some(root) = self.layer() else {
                        continue;
                    };
                    self.configure_status_layer_container(&created, &root, strip, contents_scale);
                    container = Some(created.clone());
                    created
                }
            };

            let (position, is_new) =
                match layers.binary_search_by_key(&id.raw(), |layer| layer.id.raw()) {
                    Ok(position) if layers[position].identity == identity => (position, false),
                    Ok(position) => {
                        let old = layers.remove(position);
                        self.setNeedsDisplayInRect(old.view_frame);
                        old.remove();
                        layers.insert(
                            position,
                            StatusAnimationLayer::new(id, identity, generation, &parent),
                        );
                        (position, true)
                    }
                    Err(position) => {
                        layers.insert(
                            position,
                            StatusAnimationLayer::new(id, identity, generation, &parent),
                        );
                        (position, true)
                    }
                };
            if is_new {
                #[cfg(debug_assertions)]
                self.ivars()
                    .status_layer_starts
                    .set(self.ivars().status_layer_starts.get().saturating_add(1));
            }
            let layer = &mut layers[position];
            layer.seen_generation = generation;
            layer.configure_style(&palette, style_revision);
            let (geometry_changed, progress_geometry_changed) =
                layer.configure_geometry(frame, strip, opacity, z_position, zoom, contents_scale);
            if geometry_changed {
                #[cfg(debug_assertions)]
                self.ivars().status_layer_geometry_updates.set(
                    self.ivars()
                        .status_layer_geometry_updates
                        .get()
                        .saturating_add(1),
                );
            }
            if is_new || progress_geometry_changed {
                layer.install_motion(now);
            }
            if is_new {
                // Clear the static success dot exactly when its compositor fade takes over.
                // Ordinary status edges already invalidate this area; the fade-start timer
                // has no model revision and therefore needs this targeted handoff repaint.
                self.setNeedsDisplayInRect(frame);
            }
        }

        let mut index = 0;
        while index < layers.len() {
            if layers[index].seen_generation == generation {
                index += 1;
            } else {
                let old = layers.remove(index);
                self.setNeedsDisplayInRect(old.view_frame);
                old.remove();
            }
        }
        debug_assert!(
            layers
                .windows(2)
                .all(|pair| pair[0].id.raw() < pair[1].id.raw()),
            "status layers must remain sorted by stable tab ID",
        );
        let active = !layers.is_empty();
        drop(layers);
        self.set_status_layer_container_visible(active);
    }

    pub(super) fn sync_status_animation_on_surface(&self, surface_visible: bool) {
        let now = Instant::now();
        self.sync_status_layers(now, surface_visible);
        if let Some(delay) = self.next_status_wake_on_surface(now, surface_visible) {
            self.arm_status_wake_timer(delay);
        } else {
            self.cancel_status_wake_timer();
        }
    }

    pub(crate) fn sync_status_animation(&self) {
        // This method is called while `controller_changed` may still hold an immutable
        // RefCell borrow of the tab model. Never mutate that model synchronously here.
        // An already-expired visible deadline schedules a one-shot run-loop turn;
        // `advance_status_animation` performs cleanup after the borrow ends.
        self.sync_status_animation_on_surface(self.status_surface_visible());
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
        let expired = {
            let zoom = self.ivars().metrics_zoom.get();
            let layout = self.ivars().layout.borrow();
            self.ivars()
                .tab_activities
                .borrow()
                .iter()
                .copied()
                .enumerate()
                .any(|(index, status)| {
                    status_success_expired(status, now)
                        && self.status_tab_visible(&layout, index, status, zoom)
                })
        };
        if expired && let Some(window) = self.window() {
            crate::window_background::expire_succeeded_tab_activities(
                &window,
                now,
                SUCCESS_LIFETIME,
            );
        }
        self.sync_status_animation();
    }

    fn cancel_status_wake_timer(&self) {
        if let Some(timer) = self.ivars().status_wake_timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    pub(crate) fn stop_status_animation(&self) {
        self.cancel_status_wake_timer();
        let mut layers = self.ivars().status_layers.borrow_mut();
        for layer in layers.drain(..) {
            layer.remove();
        }
        drop(layers);
        if let Some(container) = self.ivars().status_layer_container.borrow_mut().take() {
            container.removeFromSuperlayer();
        }
        self.ivars().status_layer_container_geometry.set(None);
        self.ivars().status_layer_container_visible.set(false);
    }
}

pub(super) fn tab_progress_rect(tab: NSRect, zoom: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(tab.origin.x, tab.origin.y + tab.size.height - 2.0 * zoom),
        objc2_foundation::NSSize::new(tab.size.width, 2.0 * zoom),
    )
}
