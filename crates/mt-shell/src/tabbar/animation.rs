//! Finite presentation primitives shared by tab-header motion.

use super::*;

/// C2-continuous ease-in-out with zero velocity and acceleration at both endpoints.
/// Retargeting preserves position; it starts a new easing curve from that position.
pub(super) fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[derive(Clone, Copy)]
pub(super) struct Slide {
    pub(super) value: f64,
    pub(super) from: f64,
    pub(super) target: f64,
    pub(super) started: Option<Instant>,
}

impl Slide {
    pub(super) const REST: Self = Self {
        value: 0.0,
        from: 0.0,
        target: 0.0,
        started: None,
    };

    pub(super) fn aim(mut self, target: f64, now: Instant) -> Self {
        self = self.advance(now);
        if (self.target - target).abs() < f64::EPSILON {
            return self;
        }
        self.from = self.value;
        self.target = target;
        self.started = ((self.value - target).abs() >= f64::EPSILON).then_some(now);
        self
    }

    pub(super) fn advance(self, now: Instant) -> Self {
        self.advance_over(now, DRAG_SLIDE)
    }

    pub(super) fn advance_over(mut self, now: Instant, duration: Duration) -> Self {
        let Some(started) = self.started else {
            return self;
        };
        if duration.is_zero() {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        let progress = now.duration_since(started).as_secs_f64() / duration.as_secs_f64();
        if progress >= 1.0 {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        self.value = self.from + (self.target - self.from) * ease_in_out(progress);
        self
    }

    pub(super) fn from_offset(offset: f64, now: Instant) -> Self {
        Self {
            value: offset,
            from: offset,
            target: 0.0,
            started: (offset.abs() > f64::EPSILON).then_some(now),
        }
    }

    pub(super) fn active(self) -> bool {
        self.started.is_some()
    }
}

/// One finite opacity transition. Idle headers have no animation wakeups.
#[derive(Clone, Copy)]
pub(super) struct Fade {
    pub(super) value: f64,
    pub(super) from: f64,
    pub(super) target: f64,
    pub(super) started: Option<Instant>,
}

impl Fade {
    pub(super) const OFF: Self = Self {
        value: 0.0,
        from: 0.0,
        target: 0.0,
        started: None,
    };

    pub(super) fn from_value(value: f64, target: f64, now: Instant) -> Self {
        let value = value.clamp(0.0, 1.0);
        let target = target.clamp(0.0, 1.0);
        Self {
            value,
            from: value,
            target,
            started: ((value - target).abs() > f64::EPSILON).then_some(now),
        }
    }

    pub(super) fn aim(mut self, target: f64, now: Instant, duration: Duration) -> Self {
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
        self.started = ((self.value - target).abs() >= f64::EPSILON).then_some(now);
        self
    }

    pub(super) fn advance(mut self, now: Instant, duration: Duration) -> Self {
        let Some(started) = self.started else {
            return self;
        };
        if duration.is_zero() {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        let progress = now.duration_since(started).as_secs_f64() / duration.as_secs_f64();
        if progress >= 1.0 {
            self.value = self.target;
            self.from = self.target;
            self.started = None;
            return self;
        }
        self.value = self.from + (self.target - self.from) * ease_in_out(progress);
        self
    }

    pub(super) fn active(self) -> bool {
        self.started.is_some()
    }
}

#[derive(Clone, Copy)]
pub(super) struct DropMarker {
    pub(super) rect: NSRect,
    pub(super) x_slide: Slide,
    pub(super) fade: Fade,
}

impl DropMarker {
    pub(super) fn presented_rect(self) -> NSRect {
        NSRect::new(
            NSPoint::new(self.rect.origin.x + self.x_slide.value, self.rect.origin.y),
            self.rect.size,
        )
    }

    pub(super) fn active(self) -> bool {
        self.x_slide.active() || self.fade.active()
    }
}

/// Settles marker presentation without losing an active drag operation when Reduce Motion is
/// enabled mid-hover. An already-cleared operation has no visible marker to preserve.
pub(super) fn settle_drop_marker(
    mut marker: DropMarker,
    operation_active: bool,
) -> Option<DropMarker> {
    if !operation_active {
        return None;
    }
    marker.x_slide.value = marker.x_slide.target;
    marker.x_slide.from = marker.x_slide.target;
    marker.x_slide.started = None;
    marker.fade.value = 1.0;
    marker.fade.from = 1.0;
    marker.fade.target = 1.0;
    marker.fade.started = None;
    Some(marker)
}

pub(super) struct ReleaseStructureSeed {
    pub(super) ids: Vec<TabId>,
    pub(super) positions: Vec<f64>,
}

/// One stable tab's vertical presentation offset. Keeping it singular reflects the only
/// lifted element during a pointer reorder and avoids per-tab animation storage.
#[derive(Clone, Copy)]
pub(super) struct DragElevation {
    pub(super) id: TabId,
    pub(super) slide: Slide,
}

impl ReleaseStructureSeed {
    pub(super) fn matches(&self, ids: &[TabId]) -> bool {
        self.ids == ids && self.positions.len() == ids.len()
    }
}
