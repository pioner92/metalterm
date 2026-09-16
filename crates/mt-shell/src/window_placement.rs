//! Screen placement for windows that a tab gesture creates or moves.

use objc2_app_kit::{NSScreen, NSWindow};
use objc2_foundation::{MainThreadMarker, NSPoint, NSPointInRect, NSRect};

/// The origin that keeps a whole window on one display's visible frame when it fits there.
///
/// A tear-off or a single-tab move applies the raw pointer displacement to the window
/// origin, and `setFrameOrigin:` constrains nothing: the review's own tear-off trace
/// (`docs/audits/2026-09-15-terminal-tabs-review.md:421`) left a detached window hanging
/// below the display until Window ▸ Center rescued it. A window larger than the display
/// keeps its titlebar at the top-left instead, because the titlebar is the part the user
/// needs in reach to drag it anywhere else.
pub(crate) fn constrained_window_origin(frame: NSRect, visible: NSRect) -> NSPoint {
    let top = visible.origin.y + visible.size.height;
    let top_left = NSPoint::new(visible.origin.x, top - frame.size.height);
    if !frame.origin.x.is_finite() || !frame.origin.y.is_finite() {
        return top_left;
    }
    let x = if frame.size.width >= visible.size.width {
        visible.origin.x
    } else {
        frame.origin.x.clamp(
            visible.origin.x,
            visible.origin.x + visible.size.width - frame.size.width,
        )
    };
    let y = if frame.size.height >= visible.size.height {
        top_left.y
    } else {
        frame
            .origin
            .y
            .clamp(visible.origin.y, top - frame.size.height)
    };
    NSPoint::new(x, y)
}

/// Pulls `window` onto the display under `near` (the drop point). A no-op when it already
/// fits, and when `near` lies on no display at all: a real pointer cannot leave the
/// displays, so only synthetic drag endpoints produce one, and the offscreen AppKit
/// fixtures that use them must stay offscreen rather than appear on the developer's desk.
pub(crate) fn keep_on_screen(window: &NSWindow, near: NSPoint) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(screen) = NSScreen::screens(mtm)
        .iter()
        .find(|screen| NSPointInRect(near, screen.frame()))
    else {
        return;
    };
    let frame = window.frame();
    let origin = constrained_window_origin(frame, screen.visibleFrame());
    if origin != frame.origin {
        window.setFrameOrigin(origin);
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    use super::constrained_window_origin;

    fn visible() -> NSRect {
        NSRect::new(NSPoint::new(0.0, 25.0), NSSize::new(1_440.0, 850.0))
    }

    #[test]
    fn a_window_that_fits_is_pulled_fully_inside_the_visible_frame() {
        let below_and_right = NSRect::new(NSPoint::new(1_200.0, -300.0), NSSize::new(800.0, 600.0));
        assert_eq!(
            constrained_window_origin(below_and_right, visible()),
            NSPoint::new(640.0, 25.0)
        );
        let above_the_menu_bar = NSRect::new(NSPoint::new(-80.0, 700.0), NSSize::new(800.0, 600.0));
        assert_eq!(
            constrained_window_origin(above_the_menu_bar, visible()),
            NSPoint::new(0.0, 275.0)
        );
        let inside = NSRect::new(NSPoint::new(100.0, 100.0), NSSize::new(800.0, 600.0));
        assert_eq!(constrained_window_origin(inside, visible()), inside.origin);
    }

    #[test]
    fn a_window_larger_than_the_display_keeps_its_titlebar_at_the_top_left() {
        let oversized = NSRect::new(NSPoint::new(-500.0, 900.0), NSSize::new(2_000.0, 1_000.0));
        assert_eq!(
            constrained_window_origin(oversized, visible()),
            NSPoint::new(0.0, -125.0)
        );
    }

    #[test]
    fn a_non_finite_origin_is_replaced_by_the_top_left_placement() {
        let broken = NSRect::new(NSPoint::new(f64::NAN, 10.0), NSSize::new(800.0, 600.0));
        assert_eq!(
            constrained_window_origin(broken, visible()),
            NSPoint::new(0.0, 275.0)
        );
    }
}
