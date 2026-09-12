//! The split view the panes live in, and the one thing it does differently from
//! `NSSplitView`: a vertical divider stops acting like a divider in the header band.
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

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSEvent, NSSplitView, NSSplitViewDelegate, NSSplitViewDividerStyle,
    NSView,
};
use objc2_core_graphics::CGColor;
use objc2_foundation::{MainThreadMarker, NSInteger, NSObjectProtocol, NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};

use mt_gpu::grid::TITLEBAR_POINTS;
use mt_gpu::rgb_bytes;

use crate::view::{PaneChrome, TerminalView, guard, guard_with};

/// How far either side of the drawn divider still counts as "on the divider" for a drag.
/// The strip AppKit draws is one point wide, which is a target you hunt for; every other
/// terminal that splits gives the boundary a few points of slop.
const GRAB_MARGIN_POINTS: f64 = 3.0;
const NO_ACTIVE_DIVIDER: NSInteger = -1;
const ACTIVE_DIVIDER_OPACITY: f32 = 0.7;
const DIVIDER_FADE_SECONDS: f64 = 0.2;

pub struct SplitIvars {
    active_divider: Cell<NSInteger>,
    accent_layer: RefCell<Option<Retained<CALayer>>>,
}

/// The narrowest a pane may be dragged to, in columns.
///
/// In columns rather than points because that is the unit the thing being protected is
/// measured in: twenty is about where a shell prompt plus a short command still fits on
/// one line, and below it every line of output wraps. A pane dragged past this keeps its
/// session and its child but stops being visible, and `resize_drawable` bails out below
/// one pixel, so the child is never even told it shrank.
const MIN_PANE_COLUMNS: f64 = 20.0;

/// The narrowest a stacked pane may be dragged to, in terminal rows.
///
/// Its chrome is added separately in [`PaneSplitView::limits`], so these are usable rows,
/// not the whole pane height. Five keeps a short split useful without making an ordinary
/// laptop window too tall to divide evenly.
const MIN_PANE_ROWS: f64 = 5.0;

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
/// its movement axis. A vertical divider starts below the band so the header belongs to
/// the window drag across its whole width again; a horizontal one does not cross it.
fn grab_rect(drawn: NSRect, band: f64, vertical: bool) -> NSRect {
    if vertical {
        let strip = below_band(drawn, band);
        NSRect::new(
            NSPoint::new(strip.origin.x - GRAB_MARGIN_POINTS, strip.origin.y),
            NSSize::new(
                strip.size.width + 2.0 * GRAB_MARGIN_POINTS,
                strip.size.height,
            ),
        )
    } else {
        NSRect::new(
            NSPoint::new(drawn.origin.x, drawn.origin.y - GRAB_MARGIN_POINTS),
            NSSize::new(
                drawn.size.width,
                drawn.size.height + 2.0 * GRAB_MARGIN_POINTS,
            ),
        )
    }
}

/// How far a divider may travel, given the pair of panes it sits between: `start` is the
/// near pane's leading edge and `end` the far pane's trailing edge, both along the split's
/// axis.
///
/// A divider's position is the near pane's trailing edge, and the far pane begins one
/// `thickness` past it — hence the two are not symmetric.
///
/// A split with no room for both minimums cannot honour either one, so the range collapses
/// to the point that preserves their proportion. Equal panes still land on the midpoint;
/// panes with different chrome keep different shares instead of borrowing each other's
/// header or dock.
fn divider_limits(
    start: f64,
    end: f64,
    thickness: f64,
    near_minimum: f64,
    far_minimum: f64,
) -> (f64, f64) {
    let span = (end - start - thickness).max(0.0);
    let near_minimum = near_minimum.max(0.0);
    let far_minimum = far_minimum.max(0.0);
    let wanted = near_minimum + far_minimum;
    if wanted <= span {
        return (start + near_minimum, end - thickness - far_minimum);
    }

    // Neither minimum fits. Preserve their proportion instead of arbitrarily giving the
    // pane with less chrome half the available space: equal minima still land exactly on
    // the midpoint, while a header or dock keeps the share it actually needs.
    let near_share = if wanted > 0.0 {
        span * near_minimum / wanted
    } else {
        span / 2.0
    };
    let position = start + near_share;
    (position, position)
}

/// The pane minimum along a split's axis. Horizontal chrome is explicit so the row
/// minimum protects terminal content rather than counting the header and dock as rows.
fn minimum_pane_points(vertical: bool, chrome: PaneChrome) -> f64 {
    if vertical {
        chrome.cell_width_points * MIN_PANE_COLUMNS
    } else {
        chrome.band_points + chrome.bottom_points + chrome.cell_height_points * MIN_PANE_ROWS
    }
}

/// Combines the minimums of a split subtree along the axis its parent is measuring.
/// Children arranged on that axis all consume space; children arranged across it share
/// the same span and only the largest minimum matters.
fn combine_subtree_minimums(
    same_axis: bool,
    divider_thickness: f64,
    child_minimums: impl IntoIterator<Item = Option<f64>>,
) -> Option<f64> {
    let mut minimums = child_minimums.into_iter();
    let first = minimums.next()??;
    if same_axis {
        minimums.try_fold(first, |total, minimum| {
            Some(total + divider_thickness + minimum?)
        })
    } else {
        minimums.try_fold(first, |largest, minimum| Some(largest.max(minimum?)))
    }
}

/// The minimum a pane or nested split needs along `vertical` in its parent's coordinate
/// system. This follows the actual tree rather than borrowing one leaf's chrome for all
/// of its siblings.
fn subtree_minimum_points(view: &NSView, vertical: bool) -> Option<f64> {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        return pane
            .pane_chrome()
            .map(|chrome| minimum_pane_points(vertical, chrome));
    }
    let split = view.downcast_ref::<NSSplitView>()?;
    combine_subtree_minimums(
        split.isVertical() == vertical,
        split.dividerThickness(),
        split
            .subviews()
            .iter()
            .map(|child| subtree_minimum_points(&child, vertical)),
    )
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
    #[ivars = SplitIvars]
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
                if self.rect_is_active_divider(rect) {
                    self.sync_accent_layer_rect(rect, chrome);
                }
            });
        }

        /// `NSSplitView` tracks the drag synchronously inside `mouseDown:` and returns
        /// after mouse-up. That gives the accent an exact lifetime without a tracking
        /// area, mouse-moved stream, timer, or per-frame work.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let active = self.divider_at(point);
            let initial_position = active.and_then(|index| {
                self.subviews().iter().nth(index).map(|pane| {
                    let frame = pane.frame();
                    if self.isVertical() {
                        frame.origin.x + frame.size.width
                    } else {
                        frame.origin.y + frame.size.height
                    }
                })
            });
            if let Some(index) = active {
                self.ivars().active_divider.set(index as NSInteger);
                self.sync_accent_layer(index);
                self.fade_accent_layer(true);
                self.invalidate_divider(index);
            }
            guard("split mouseDown:", || {
                let _: () = unsafe { msg_send![super(self), mouseDown: event] };
            });
            if let Some(index) = active {
                self.sync_accent_layer(index);
                self.fade_accent_layer(false);
                self.ivars().active_divider.set(NO_ACTIVE_DIVIDER);
                // The divider may have moved far from the rect invalidated on mouse-down.
                self.invalidate_divider(index);
                let final_position = self.subviews().iter().nth(index).map(|pane| {
                    let frame = pane.frame();
                    if self.isVertical() {
                        frame.origin.x + frame.size.width
                    } else {
                        frame.origin.y + frame.size.height
                    }
                });
                if restoration_divider_moved(initial_position, final_position)
                    && let Some(window) = self.window()
                {
                    crate::app::invalidate_window_restoration(&window);
                }
            }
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
            if self.isVertical() && claimed_here && inside.y < self.chrome().band_points {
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
                grab_rect(drawn, self.chrome().band_points, self.isVertical())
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

fn restoration_divider_moved(before: Option<f64>, after: Option<f64>) -> bool {
    before.zip(after).is_some_and(|(before, after)| {
        before.is_finite() && after.is_finite() && (after - before).abs() >= 0.01
    })
}

unsafe impl NSObjectProtocol for PaneSplitView {}

impl PaneSplitView {
    /// A split on either axis with a thin divider.
    pub fn new(mtm: MainThreadMarker, frame: NSRect, vertical: bool) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SplitIvars {
            active_divider: Cell::new(NO_ACTIVE_DIVIDER),
            accent_layer: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        this.setWantsLayer(true);
        this.setVertical(vertical);
        this.setDividerStyle(NSSplitViewDividerStyle::Thin);
        // `NSSplitView` does not retain its delegate, so being its own is not a cycle.
        this.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        this
    }

    fn active_divider(&self) -> Option<usize> {
        usize::try_from(self.ivars().active_divider.get()).ok()
    }

    fn accent_layer(&self) -> Option<Retained<CALayer>> {
        if let Some(layer) = self.ivars().accent_layer.borrow().as_ref() {
            return Some(layer.clone());
        }
        let parent = self.layer()?;
        let layer = CALayer::new();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        layer.setOpacity(0.0);
        layer.setZPosition(1_000.0);
        parent.addSublayer(&layer);
        CATransaction::commit();
        *self.ivars().accent_layer.borrow_mut() = Some(layer.clone());
        Some(layer)
    }

    fn sync_accent_layer(&self, index: usize) {
        let Some(rect) = self.divider_rect(index) else {
            return;
        };
        self.sync_accent_layer_rect(rect, self.chrome());
    }

    fn sync_accent_layer_rect(&self, rect: NSRect, chrome: PaneChrome) {
        let Some(layer) = self.accent_layer() else {
            return;
        };
        let rect = below_band(rect, chrome.band_points);
        let [r, g, b, _] = chrome.theme.accent.to_be_bytes();
        let channel = |value: u8| f64::from(value) / 255.0;
        let color = CGColor::new_srgb(channel(r), channel(g), channel(b), 1.0);
        // A divider follows the pointer exactly. Only opacity is animated; animating its
        // frame would make the highlight visibly trail behind the actual hit target.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        layer.setFrame(rect);
        layer.setBackgroundColor(Some(&color));
        CATransaction::commit();
    }

    fn fade_accent_layer(&self, visible: bool) {
        let Some(layer) = self.ivars().accent_layer.borrow().as_ref().cloned() else {
            return;
        };
        // Core Animation owns the interpolation, so the CPU performs no per-frame work.
        CATransaction::begin();
        CATransaction::setAnimationDuration(DIVIDER_FADE_SECONDS);
        layer.setOpacity(if visible { ACTIVE_DIVIDER_OPACITY } else { 0.0 });
        CATransaction::commit();
    }

    fn divider_rect(&self, index: usize) -> Option<NSRect> {
        let near = self.subviews().iter().nth(index)?.frame();
        let bounds = self.bounds();
        let thickness = self.dividerThickness();
        Some(if self.isVertical() {
            NSRect::new(
                NSPoint::new(near.origin.x + near.size.width, bounds.origin.y),
                NSSize::new(thickness, bounds.size.height),
            )
        } else {
            NSRect::new(
                NSPoint::new(bounds.origin.x, near.origin.y + near.size.height),
                NSSize::new(bounds.size.width, thickness),
            )
        })
    }

    fn divider_at(&self, point: NSPoint) -> Option<usize> {
        let band = self.chrome().band_points;
        (0..self.subviews().len().saturating_sub(1)).find(|&index| {
            self.divider_rect(index).is_some_and(|rect| {
                let hit = grab_rect(rect, band, self.isVertical());
                point.x >= hit.origin.x
                    && point.x <= hit.origin.x + hit.size.width
                    && point.y >= hit.origin.y
                    && point.y <= hit.origin.y + hit.size.height
            })
        })
    }

    fn rect_is_active_divider(&self, rect: NSRect) -> bool {
        let Some(active) = self.active_divider() else {
            return false;
        };
        let Some(wanted) = self.divider_rect(active) else {
            return false;
        };
        if self.isVertical() {
            (rect.origin.x - wanted.origin.x).abs() <= 0.5
        } else {
            (rect.origin.y - wanted.origin.y).abs() <= 0.5
        }
    }

    fn invalidate_divider(&self, index: usize) {
        if let Some(rect) = self.divider_rect(index) {
            self.setNeedsDisplayInRect(rect);
        }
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
                cell_width_points: 0.0,
                cell_height_points: 0.0,
                bottom_points: 0.0,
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
        let index = usize::try_from(index).ok()?;
        let subviews = self.subviews();
        let near_view = subviews.iter().nth(index)?;
        let far_view = subviews.iter().nth(index + 1)?;
        let near = near_view.frame();
        let far = far_view.frame();
        let (start, end) = if self.isVertical() {
            (near.origin.x, far.origin.x + far.size.width)
        } else {
            (near.origin.y, far.origin.y + far.size.height)
        };
        if end <= start {
            return None;
        }
        let near_minimum = subtree_minimum_points(&near_view, self.isVertical())?;
        let far_minimum = subtree_minimum_points(&far_view, self.isVertical())?;
        Some(divider_limits(
            start,
            end,
            self.dividerThickness(),
            near_minimum,
            far_minimum,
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

/// Fills `rect` with a packed theme colour. By design: no literals, and both of the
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
        ACTIVE_DIVIDER_OPACITY, DIVIDER_FADE_SECONDS, GRAB_MARGIN_POINTS, MINIMUM_SUSPENDED,
        band_slice, below_band, combine_subtree_minimums, divider_limits, grab_rect,
        minimum_pane_points, restoration_divider_moved, without_pane_minimum,
    };
    use crate::view::PaneChrome;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    /// A full-height divider rect, as AppKit hands one over for a vertical split.
    fn strip(height: f64) -> NSRect {
        NSRect::new(NSPoint::new(200.0, 0.0), NSSize::new(1.0, height))
    }

    #[test]
    fn restoration_is_invalidated_only_when_a_divider_really_moves() {
        assert!(!restoration_divider_moved(None, Some(20.0)));
        assert!(!restoration_divider_moved(Some(20.0), None));
        assert!(!restoration_divider_moved(Some(20.0), Some(20.009)));
        assert!(!restoration_divider_moved(Some(f64::NAN), Some(30.0)));
        assert!(!restoration_divider_moved(Some(30.0), Some(f64::INFINITY)));
        assert!(restoration_divider_moved(Some(20.0), Some(20.01)));
        assert!(restoration_divider_moved(Some(20.0), Some(30.0)));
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

    #[test]
    fn dragged_divider_uses_the_requested_opacity_and_fade_duration() {
        assert_eq!(ACTIVE_DIVIDER_OPACITY, 0.7);
        assert_eq!(DIVIDER_FADE_SECONDS, 0.2);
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
        let grab = grab_rect(rect, 0.0, true);
        assert_eq!(grab.origin.x, rect.origin.x - GRAB_MARGIN_POINTS);
        assert_eq!(grab.size.width, rect.size.width + 2.0 * GRAB_MARGIN_POINTS);
        assert_eq!(grab.size.height, rect.size.height);
    }

    /// And it starts below the band: a click in the header must reach the pane, which is
    /// what drags the window.
    #[test]
    fn the_grab_area_starts_below_the_band() {
        let grab = grab_rect(strip(600.0), 57.6, true);
        assert_eq!(grab.origin.y, 57.6);
        assert_eq!(grab.size.height, 600.0 - 57.6);
    }

    /// A horizontal divider gets the same slop on its own axis and is never trimmed by
    /// the window's header band: it sits between two panes, not through their shared top.
    #[test]
    fn a_horizontal_divider_is_widened_vertically() {
        let rect = NSRect::new(NSPoint::new(0.0, 300.0), NSSize::new(900.0, 1.0));
        let grab = grab_rect(rect, 57.6, false);
        assert_eq!(grab.origin.x, rect.origin.x);
        assert_eq!(grab.size.width, rect.size.width);
        assert_eq!(grab.origin.y, rect.origin.y - GRAB_MARGIN_POINTS);
        assert_eq!(
            grab.size.height,
            rect.size.height + 2.0 * GRAB_MARGIN_POINTS
        );
    }

    /// The horizontal minimum leaves five real rows after both chrome bands; the vertical
    /// one remains the existing twenty-column rule.
    #[test]
    fn pane_minimum_uses_the_cell_dimension_for_its_axis() {
        let chrome = PaneChrome {
            band_points: 58.0,
            bottom_points: 48.0,
            cell_width_points: 8.0,
            cell_height_points: 20.0,
            theme: mt_core::default_theme(),
        };
        assert_eq!(minimum_pane_points(true, chrome), 160.0);
        assert_eq!(minimum_pane_points(false, chrome), 206.0);
    }

    /// The ordinary case: each pane keeps its minimum, and the far pane's minimum is
    /// measured past the divider's own thickness rather than up to it.
    #[test]
    fn a_divider_stops_a_minimum_pane_short_of_either_end() {
        let (min, max) = divider_limits(0.0, 1000.0, 1.0, 160.0, 160.0);
        assert_eq!(min, 160.0);
        assert_eq!(max, 1000.0 - 1.0 - 160.0);
        assert!(min < max);
    }

    /// Not measured from zero: a divider deeper in the window is bounded by *its* pair of
    /// panes, not by the split's origin.
    #[test]
    fn the_limits_follow_the_pair_of_panes_the_divider_sits_between() {
        let (min, max) = divider_limits(400.0, 900.0, 1.0, 100.0, 100.0);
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
        let (min, max) = divider_limits(0.0, 100.0, 1.0, 160.0, 160.0);
        assert_eq!(min, 49.5, "half of the 99 pt the two panes have to share");
        assert_eq!(max, min, "the range is a point, not inverted");
        assert!(max >= min);
    }

    /// And the halving only applies when the minimum does not fit: a roomy split keeps it
    /// exactly, or a drag could collapse a pane after all.
    #[test]
    fn a_split_with_room_keeps_the_whole_minimum() {
        let (min, max) = divider_limits(0.0, 1000.0, 1.0, 160.0, 160.0);
        assert_eq!(min, 160.0);
        assert_eq!(max, 839.0);
    }

    /// A top pane owns the header and a lower pane does not. Their travel limits must
    /// preserve those distinct minimums instead of charging the header to both sides.
    #[test]
    fn different_chrome_produces_asymmetric_divider_limits() {
        let (min, max) = divider_limits(0.0, 1000.0, 1.0, 206.0, 148.0);
        assert_eq!(min, 206.0);
        assert_eq!(max, 851.0);

        let (tight_min, tight_max) = divider_limits(0.0, 301.0, 1.0, 206.0, 148.0);
        let expected = 300.0 * 206.0 / (206.0 + 148.0);
        assert!((tight_min - expected).abs() < f64::EPSILON);
        assert_eq!(tight_max, tight_min);
    }

    /// A subtree split on the measured axis consumes all of its children; one split
    /// across that axis gives them the same span and therefore needs only the largest.
    #[test]
    fn nested_split_minimums_follow_their_axis() {
        assert_eq!(
            combine_subtree_minimums(true, 1.0, [160.0, 180.0, 200.0].map(Some)),
            Some(542.0)
        );
        assert_eq!(
            combine_subtree_minimums(false, 1.0, [160.0, 180.0, 200.0].map(Some)),
            Some(200.0)
        );
        assert_eq!(combine_subtree_minimums(true, 1.0, []), None);
        assert_eq!(
            combine_subtree_minimums(true, 1.0, [Some(160.0), None]),
            None,
            "one unavailable child must suspend the constraint, not disappear from it"
        );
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
