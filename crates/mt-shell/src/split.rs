//! The split view the panes live in, and the one thing it does differently from
//! `NSSplitView`: its divider stops at the header band.
//!
//! The window is `FullSizeContentView` and every pane paints its own titlebar band, so a
//! stock divider runs from the window's top edge to its bottom — an opaque strip straight
//! through a band that is supposed to read as one continuous piece of chrome. Measured
//! offscreen (`examples/divider_probe.rs`), which is also where the two facts this module
//! leans on came from: `NSSplitView` is **flipped**, so the band comes off the *origin*;
//! and handing `super` a shortened rect leaves the band's share of the strip painted with
//! nothing at all — transparent, showing the window background rather than the pane's
//! header fill. So this class paints the whole strip itself and never calls `super`.
//!
//! Nothing here runs per frame: `drawDividerInRect:` is AppKit's relayout, not the render
//! loop.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSSplitView, NSSplitViewDelegate, NSSplitViewDividerStyle, NSView,
};
use objc2_foundation::{MainThreadMarker, NSInteger, NSObjectProtocol, NSPoint, NSRect, NSSize};

use mt_gpu::grid::TITLEBAR_POINTS;
use mt_gpu::rgb_bytes;

use crate::view::{PaneChrome, TerminalView, guard, guard_with};

/// How far either side of the drawn divider still counts as "on the divider" for a drag.
/// The strip AppKit draws is one point wide, which is a target you hunt for; every other
/// terminal that splits gives the boundary a few points of slop.
const GRAB_MARGIN_POINTS: f64 = 3.0;

/// The narrowest a pane may be dragged to, in columns.
///
/// In columns rather than points because that is the unit the thing being protected is
/// measured in: twenty is about where a shell prompt plus a short command still fits on
/// one line, and below it every line of output wraps. A pane dragged past this keeps its
/// session and its child but stops being visible, and `resize_drawable` bails out below
/// one pixel, so the child is never even told it shrank.
const MIN_PANE_COLUMNS: f64 = 20.0;

/// The part of `rect` that lies inside the header band, in the split's flipped
/// coordinates: y grows downward from the top edge, so the band is `0..band`.
///
/// Taken against the split's own y rather than the rect's height so that a partial rect —
/// or a horizontal split's divider, which sits at some y of its own — is cut in the right
/// place instead of `band` points from wherever the rect happens to start.
fn band_slice(rect: NSRect, band: f64) -> NSRect {
    let top = rect.origin.y;
    let bottom = top + rect.size.height.max(0.0);
    let cut = band.clamp(top, bottom);
    NSRect::new(
        NSPoint::new(rect.origin.x, top),
        NSSize::new(rect.size.width, cut - top),
    )
}

/// The rest of `rect`: everything below the band, which is where the panes are and the
/// only place a divider between them means anything.
fn below_band(rect: NSRect, band: f64) -> NSRect {
    let top = rect.origin.y;
    let bottom = top + rect.size.height.max(0.0);
    let cut = band.clamp(top, bottom);
    NSRect::new(
        NSPoint::new(rect.origin.x, cut),
        NSSize::new(rect.size.width, bottom - cut),
    )
}

/// The area a click has to land in to start a divider drag: the drawn strip widened on
/// both sides, and starting below the band so the header belongs to the window drag
/// across its whole width again.
fn grab_rect(drawn: NSRect, band: f64) -> NSRect {
    let strip = below_band(drawn, band);
    NSRect::new(
        NSPoint::new(strip.origin.x - GRAB_MARGIN_POINTS, strip.origin.y),
        NSSize::new(
            strip.size.width + 2.0 * GRAB_MARGIN_POINTS,
            strip.size.height,
        ),
    )
}

/// How far a divider may travel, given the pair of panes it sits between: `start` is the
/// near pane's leading edge and `end` the far pane's trailing edge, both along the split's
/// axis.
///
/// A divider's position is the near pane's trailing edge, and the far pane begins one
/// `thickness` past it — hence the two are not symmetric.
///
/// A split with no room for two minimum panes cannot honour the minimum, so it is halved
/// rather than applied: the range collapses to the midpoint instead of pinning the divider
/// a whole minimum in from one end. Measured — `even_dividers` sets its positions *through*
/// these callbacks, and without the halving a 300 pt split came out 180/119 where an even
/// share is 149.5 each, with the far pane under the minimum anyway.
fn divider_limits(start: f64, end: f64, thickness: f64, min_pane: f64) -> (f64, f64) {
    let span = (end - start - thickness).max(0.0);
    let min_pane = min_pane.min(span / 2.0);
    let min = start + min_pane;
    let max = end - thickness - min_pane;
    (min, max.max(min))
}

thread_local! {
    /// Whether the minimum above is currently suspended. Every divider move AppKit makes
    /// runs on this thread, so a plain `Cell` is the whole of the handover.
    static MINIMUM_SUSPENDED: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with [`MIN_PANE_COLUMNS`] not enforced, and puts the minimum back however `f`
/// ends.
///
/// Only `⌘⇧↩` uses this. Maximizing a pane collapses its neighbours to nothing, which is
/// precisely what the minimum exists to refuse — and the restore hands back positions that
/// were legal when they were taken, so passing them through the clamp again could only
/// round them. The previous value is saved rather than assumed false, so a nested scope
/// cannot end with the minimum off.
pub(crate) fn without_pane_minimum<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            MINIMUM_SUSPENDED.set(self.0);
        }
    }
    let _restore = Restore(MINIMUM_SUSPENDED.replace(true));
    f()
}

define_class!(
    #[unsafe(super(NSSplitView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTPaneSplitView"]
    pub struct PaneSplitView;

    impl PaneSplitView {
        /// Paints the whole strip: the band's height in the header's own fill, the rest in
        /// the hairline the header rule already uses. `super` is deliberately never called
        /// — see the module note.
        #[unsafe(method(drawDividerInRect:))]
        fn draw_divider_in_rect(&self, rect: NSRect) {
            // Fallback is "paint nothing": an unpainted strip is a cosmetic defect, and it
            // is the whole cost of a failure here (#59).
            guard("drawDividerInRect:", || {
                let chrome = self.chrome();
                fill(band_slice(rect, chrome.band_points), chrome.theme.bg_up());
                fill(below_band(rect, chrome.band_points), chrome.theme.line());
            });
        }

        /// In the band, every point belongs to a pane.
        ///
        /// Trimming the effective rect stops the *drag* from starting there, but AppKit
        /// still lays the panes out with a divider-wide gap between them over the whole
        /// height, and no subview covers it — so the split itself answers for that one
        /// point of the header, and a window drag that starts on it goes nowhere.
        /// Measured: without this, `+0` in the band reads `DIVIDER` (`divider_probe`).
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            // `Option` defaults to `None`, which is the safe answer: "no view here" sends
            // the click to the window, where it does nothing. Naming a view that then
            // cannot handle the event would be worse (#59).
            guard("hitTest:", || {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            let me: &NSView = self;
            let claimed_here = hit.as_deref().is_some_and(|view| std::ptr::eq(view, me));
            // SAFETY: main thread, and reading the view tree mutates nothing.
            let inside = self.convertPoint_fromView(point, unsafe { self.superview() }.as_deref());
            // `chrome` is behind the first test, so an ordinary hit on a pane pays for
            // one point conversion and nothing else.
            if claimed_here && inside.y < self.chrome().band_points {
                self.pane_nearest(inside).or(hit)
            } else {
                hit
            }
            })
        }
    }

    unsafe impl NSSplitViewDelegate for PaneSplitView {
        /// Moves the grab area off the band, and widens it.
        #[unsafe(method(splitView:effectiveRect:forDrawnRect:ofDividerAtIndex:))]
        fn effective_rect(
            &self,
            _split: &NSSplitView,
            _proposed: NSRect,
            drawn: NSRect,
            _index: NSInteger,
        ) -> NSRect {
            // Fallback is the drawn rect: the grab area stops being widened, which costs
            // precision on the drag and nothing else. A zero rect would make the divider
            // undraggable, so `Default` is not the answer here (#59).
            guard_with("splitView:effectiveRect:", drawn, || {
                grab_rect(drawn, self.chrome().band_points)
            })
        }

        #[unsafe(method(splitView:constrainMinCoordinate:ofSubviewAt:))]
        fn constrain_min(&self, _split: &NSSplitView, proposed: f64, index: NSInteger) -> f64 {
            // `proposed`, never `f64::default()`: 0.0 is a *meaningful* coordinate here and
            // answering it collapses the pane being dragged. AppKit's own proposal means
            // "no constraint", which is the right thing to fall back to (#59).
            guard_with("splitView:constrainMinCoordinate:", proposed, || {
                self.limits(index).map_or(proposed, |(min, _)| min)
            })
        }

        #[unsafe(method(splitView:constrainMaxCoordinate:ofSubviewAt:))]
        fn constrain_max(&self, _split: &NSSplitView, proposed: f64, index: NSInteger) -> f64 {
            // See `constrain_min`: 0.0 would collapse the pane.
            guard_with("splitView:constrainMaxCoordinate:", proposed, || {
                self.limits(index).map_or(proposed, |(_, max)| max)
            })
        }
    }
);

unsafe impl NSObjectProtocol for PaneSplitView {}

impl PaneSplitView {
    /// A vertical split with a thin divider, which is the only kind `split_terminal`
    /// builds.
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setVertical(true);
        this.setDividerStyle(NSSplitViewDividerStyle::Thin);
        // `NSSplitView` does not retain its delegate, so being its own is not a cycle.
        this.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        this
    }

    /// What a pane says about the chrome the divider has to match, or the shipped
    /// defaults when there is no terminal under this split to ask.
    fn chrome(&self) -> PaneChrome {
        self.first_pane()
            .and_then(|pane| pane.pane_chrome())
            .unwrap_or(PaneChrome {
                band_points: TITLEBAR_POINTS,
                // Only reachable before a pane exists; the live palette is a pane's.
                theme: mt_core::default_theme(),
                cell_points: 0.0,
            })
    }

    /// The first terminal anywhere below this split. Nested splits mean a direct subview
    /// is not always a pane.
    fn first_pane(&self) -> Option<Retained<TerminalView>> {
        fn descend(view: &NSView) -> Option<Retained<TerminalView>> {
            if let Some(pane) = view.downcast_ref::<TerminalView>() {
                return Some(pane.retain());
            }
            view.subviews().iter().find_map(|sub| descend(&sub))
        }
        let me: &NSView = self;
        me.subviews().iter().find_map(|sub| descend(&sub))
    }

    /// Whatever the pane nearest `inside` says is at the point, with the point pulled
    /// inside that pane's frame first — it sits in the gap between two of them, where a
    /// subview asked about it as it stands would answer nothing.
    fn pane_nearest(&self, inside: NSPoint) -> Option<Retained<NSView>> {
        let subviews = self.subviews();
        let nearest = subviews
            .iter()
            .min_by(|a, b| gap_to(a.frame(), inside).total_cmp(&gap_to(b.frame(), inside)))?;
        let frame = nearest.frame();
        // Half a point in from the far edge: the edge itself belongs to the next view.
        let pulled = NSPoint::new(
            inside
                .x
                .clamp(frame.origin.x, frame.origin.x + frame.size.width - 0.5),
            inside
                .y
                .clamp(frame.origin.y, frame.origin.y + frame.size.height - 0.5),
        );
        nearest.hitTest(pulled)
    }

    /// The travel limits for divider `index`, or `None` when there is nothing to measure
    /// against — mid-layout the panes can still be zero-width, and `even_dividers` sets
    /// positions through these very callbacks, so a made-up range there would move the
    /// divider the caller just placed.
    fn limits(&self, index: NSInteger) -> Option<(f64, f64)> {
        // First, so an ordinary drag pays one thread-local read and a maximize pays
        // nothing else at all: `None` here hands AppKit's own proposal straight back,
        // and AppKit's own proposal is "this pane may collapse to nothing".
        if MINIMUM_SUSPENDED.get() {
            return None;
        }
        let cell = self.first_pane()?.pane_chrome()?.cell_points;
        let index = usize::try_from(index).ok()?;
        let subviews = self.subviews();
        let near = subviews.iter().nth(index)?.frame();
        let far = subviews.iter().nth(index + 1)?.frame();
        let (start, end) = if self.isVertical() {
            (near.origin.x, far.origin.x + far.size.width)
        } else {
            (near.origin.y, far.origin.y + far.size.height)
        };
        if end <= start {
            return None;
        }
        Some(divider_limits(
            start,
            end,
            self.dividerThickness(),
            cell * MIN_PANE_COLUMNS,
        ))
    }
}

/// How far `point` lies outside `frame`, squared. Zero inside it.
fn gap_to(frame: NSRect, point: NSPoint) -> f64 {
    let dx = (frame.origin.x - point.x)
        .max(point.x - (frame.origin.x + frame.size.width))
        .max(0.0);
    let dy = (frame.origin.y - point.y)
        .max(point.y - (frame.origin.y + frame.size.height))
        .max(0.0);
    dx * dx + dy * dy
}

/// Fills `rect` with a packed theme colour. `THEMES.md` §1: no literals, and both of the
/// divider's colours are ones the header already paints.
fn fill(rect: NSRect, color: u32) {
    if rect.size.width <= 0.0 || rect.size.height <= 0.0 {
        return;
    }
    let [r, g, b] = rgb_bytes(color);
    let channel = |v: u8| f64::from(v) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(r), channel(g), channel(b), 1.0).setFill();
    NSBezierPath::fillRect(rect);
}

#[cfg(test)]
mod tests {
    use super::{
        GRAB_MARGIN_POINTS, MINIMUM_SUSPENDED, band_slice, below_band, divider_limits, grab_rect,
        without_pane_minimum,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    /// A full-height divider rect, as AppKit hands one over for a vertical split.
    fn strip(height: f64) -> NSRect {
        NSRect::new(NSPoint::new(200.0, 0.0), NSSize::new(1.0, height))
    }

    /// The two pieces tile the whole strip with no gap and no overlap — the band's own
    /// height, then everything below it. A gap is a transparent hole showing the window
    /// background, which is the failure trimming alone produced.
    #[test]
    fn the_band_and_the_hairline_tile_the_whole_divider() {
        let rect = strip(600.0);
        let band = band_slice(rect, 57.6);
        let rest = below_band(rect, 57.6);
        assert_eq!(band.origin.y, 0.0);
        assert_eq!(band.size.height, 57.6);
        assert_eq!(rest.origin.y, 57.6);
        assert_eq!(rest.size.height, 600.0 - 57.6);
        assert_eq!(
            band.size.height + rest.size.height,
            rect.size.height,
            "no strip of the divider may go unpainted"
        );
    }

    /// Flipped coordinates: the band comes off the *origin*, so trimming moves y down as
    /// well as shortening. Shrinking the height alone would clear the wrong end.
    #[test]
    fn the_trim_moves_the_origin_down_because_the_split_is_flipped() {
        let rest = below_band(strip(600.0), 48.0);
        assert_eq!(rest.origin.y, 48.0);
        assert!(rest.origin.y > strip(600.0).origin.y);
    }

    /// A window shorter than its own header band: the band takes everything and the
    /// hairline is empty, rather than either of them reaching past the rect.
    #[test]
    fn a_divider_shorter_than_the_band_is_all_band() {
        let rect = strip(20.0);
        let band = band_slice(rect, 57.6);
        let rest = below_band(rect, 57.6);
        assert_eq!(band.size.height, 20.0);
        assert_eq!(rest.size.height, 0.0, "nothing is left below the band");
        assert_eq!(rest.origin.y, 20.0, "and it starts at the rect's own end");
    }

    /// Zero height in, zero height out, both ways — `fill` skips these, and the arithmetic
    /// must not produce a negative height for it to skip.
    #[test]
    fn a_zero_height_divider_produces_two_empty_rects() {
        let rect = strip(0.0);
        assert_eq!(band_slice(rect, 57.6).size.height, 0.0);
        assert_eq!(below_band(rect, 57.6).size.height, 0.0);
        assert_eq!(band_slice(rect, 0.0).size.height, 0.0);
        assert_eq!(below_band(rect, 0.0).size.height, 0.0);
    }

    /// With no band to trim the strip is grabbable over its whole length; the widening is
    /// the other half of the fix, and it is symmetric.
    #[test]
    fn the_grab_area_is_widened_on_both_sides() {
        let rect = strip(600.0);
        let grab = grab_rect(rect, 0.0);
        assert_eq!(grab.origin.x, rect.origin.x - GRAB_MARGIN_POINTS);
        assert_eq!(grab.size.width, rect.size.width + 2.0 * GRAB_MARGIN_POINTS);
        assert_eq!(grab.size.height, rect.size.height);
    }

    /// And it starts below the band: a click in the header must reach the pane, which is
    /// what drags the window.
    #[test]
    fn the_grab_area_starts_below_the_band() {
        let grab = grab_rect(strip(600.0), 57.6);
        assert_eq!(grab.origin.y, 57.6);
        assert_eq!(grab.size.height, 600.0 - 57.6);
    }

    /// The ordinary case: each pane keeps its minimum, and the far pane's minimum is
    /// measured past the divider's own thickness rather than up to it.
    #[test]
    fn a_divider_stops_a_minimum_pane_short_of_either_end() {
        let (min, max) = divider_limits(0.0, 1000.0, 1.0, 160.0);
        assert_eq!(min, 160.0);
        assert_eq!(max, 1000.0 - 1.0 - 160.0);
        assert!(min < max);
    }

    /// Not measured from zero: a divider deeper in the window is bounded by *its* pair of
    /// panes, not by the split's origin.
    #[test]
    fn the_limits_follow_the_pair_of_panes_the_divider_sits_between() {
        let (min, max) = divider_limits(400.0, 900.0, 1.0, 100.0);
        assert_eq!(min, 500.0);
        assert_eq!(max, 799.0);
    }

    /// A split too narrow for two minimum panes: the range collapses to the **midpoint**,
    /// never to an inverted one. A max below the min is a range AppKit clamps into
    /// backwards; a min that keeps the whole minimum here is worse than useless, because
    /// `even_dividers` places its dividers through these callbacks and the far pane ends
    /// up under the minimum regardless — measured, a 300 pt split came out 180/119.
    #[test]
    fn a_split_too_narrow_for_two_panes_lands_its_divider_in_the_middle() {
        let (min, max) = divider_limits(0.0, 100.0, 1.0, 160.0);
        assert_eq!(min, 49.5, "half of the 99 pt the two panes have to share");
        assert_eq!(max, min, "the range is a point, not inverted");
        assert!(max >= min);
    }

    /// And the halving only applies when the minimum does not fit: a roomy split keeps it
    /// exactly, or a drag could collapse a pane after all.
    #[test]
    fn a_split_with_room_keeps_the_whole_minimum() {
        let (min, max) = divider_limits(0.0, 1000.0, 1.0, 160.0);
        assert_eq!(min, 160.0);
        assert_eq!(max, 839.0);
    }

    /// The maximize scope covers exactly itself. A minimum left suspended is a divider a
    /// later drag could collapse a pane with, which is the state this whole clamp exists
    /// to prevent — including when the scope ends by unwinding.
    #[test]
    fn the_minimum_comes_back_however_the_scope_ends() {
        assert!(!MINIMUM_SUSPENDED.get(), "off before anyone asks");
        without_pane_minimum(|| {
            assert!(MINIMUM_SUSPENDED.get());
            // Nested, because the restore saves what it found rather than assuming.
            without_pane_minimum(|| assert!(MINIMUM_SUSPENDED.get()));
            assert!(
                MINIMUM_SUSPENDED.get(),
                "the inner scope was not the outer one"
            );
        });
        assert!(!MINIMUM_SUSPENDED.get());

        let panicked = std::panic::catch_unwind(|| without_pane_minimum(|| panic!("in scope")));
        assert!(panicked.is_err());
        assert!(
            !MINIMUM_SUSPENDED.get(),
            "a panic must not leave it suspended"
        );
    }
}
