//! Offscreen probe: what an `NSSplitView` divider actually paints, and whether a
//! subclass can trim it.
//!
//! Throwaway. The window is never ordered front and the app takes `Prohibited`
//! activation policy, so nothing appears on screen and nothing steals focus.
//!
//! Run: `cargo run -p mt-shell --example divider_probe`

use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBezierPath,
    NSBitmapImageRep, NSColor, NSSplitView, NSSplitViewDelegate, NSSplitViewDividerStyle, NSView,
    NSWindow, NSWindowStyleMask,
};
use objc2::runtime::ProtocolObject;
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

const W: f64 = 400.0;
const H: f64 = 300.0;
/// The band the pane's own Metal chrome paints as the titlebar.
const BAND: f64 = 48.0;

#[derive(Default)]
struct PaneIvars {
    /// 0 = left (red), 1 = right (blue).
    which: std::cell::Cell<u8>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTProbePane"]
    #[ivars = PaneIvars]
    struct ProbePane;

    impl ProbePane {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let color = if self.ivars().which.get() == 0 {
                unsafe { NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.0, 0.0, 1.0) }
            } else {
                unsafe { NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 1.0, 1.0) }
            };
            unsafe {
                color.setFill();
                NSBezierPath::fillRect(self.bounds());
            }
        }
    }
);

impl ProbePane {
    fn new(mtm: MainThreadMarker, which: u8) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PaneIvars::default());
        let this: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, H))]
        };
        this.ivars().which.set(which);
        this
    }
}

define_class!(
    #[unsafe(super(NSSplitView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTProbeSplit"]
    #[ivars = std::cell::Cell<Case>]
    struct ProbeSplit;

    impl ProbeSplit {
        /// Trims the divider so it stops below the titlebar band, the fix under test.
        #[unsafe(method(drawDividerInRect:))]
        fn draw_divider_in_rect(&self, rect: NSRect) {
            match self.ivars().get() {
                Case::AsShipped | Case::ZeroThickness => {
                    let _: () = unsafe { msg_send![super(self), drawDividerInRect: rect] };
                }
                Case::TrimTop | Case::EffectiveRect => {
                    // Measured: this view is flipped, so the band comes off the origin.
                    let trimmed = NSRect::new(
                        NSPoint::new(rect.origin.x, rect.origin.y + BAND),
                        NSSize::new(rect.size.width, (rect.size.height - BAND).max(0.0)),
                    );
                    let _: () = unsafe { msg_send![super(self), drawDividerInRect: trimmed] };
                }
            }
        }

        #[unsafe(method(dividerThickness))]
        fn divider_thickness(&self) -> f64 {
            match self.ivars().get() {
                Case::ZeroThickness => 0.0,
                _ => unsafe { msg_send![super(self), dividerThickness] },
            }
        }
    }

    unsafe impl NSSplitViewDelegate for ProbeSplit {
        /// Replaces the grab area outright: 6 pt wide for an easy grab, and starting
        /// below the band so the header belongs to the window drag.
        #[unsafe(method(splitView:effectiveRect:forDrawnRect:ofDividerAtIndex:))]
        fn effective_rect(
            &self,
            _split: &NSSplitView,
            _effective: NSRect,
            drawn: NSRect,
            _index: isize,
        ) -> NSRect {
            if self.ivars().get() != Case::EffectiveRect {
                return drawn;
            }
            NSRect::new(
                NSPoint::new(drawn.origin.x - 3.0, drawn.origin.y + BAND),
                NSSize::new(drawn.size.width + 6.0, (drawn.size.height - BAND).max(0.0)),
            )
        }

        /// A grab strip for a divider that draws nothing: 6 pt wide, centred on the
        /// boundary, and stopping below the band so the header stays draggable.
        #[unsafe(method(splitView:additionalEffectiveRectOfDividerAtIndex:))]
        fn additional_effective_rect(&self, _split: &NSSplitView, index: isize) -> NSRect {
            if self.ivars().get() != Case::ZeroThickness {
                return NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            }
            let subviews = self.subviews();
            let Some(left) = subviews.iter().nth(index as usize) else {
                return NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            };
            let edge = left.frame().origin.x + left.frame().size.width;
            let h = self.bounds().size.height;
            NSRect::new(NSPoint::new(edge - 3.0, BAND), NSSize::new(6.0, (h - BAND).max(0.0)))
        }
    }
);

unsafe impl objc2_foundation::NSObjectProtocol for ProbeSplit {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    AsShipped,
    TrimTop,
    ZeroThickness,
    /// The candidate: drawn trimmed *and* grabbed only below the band.
    EffectiveRect,
}

/// The colour at one bitmap pixel, as 8-bit sRGB.
fn pixel(rep: &NSBitmapImageRep, x: isize, y: isize) -> (u8, u8, u8, u8) {
    let Some(color) = (unsafe { rep.colorAtX_y(x, y) }) else {
        return (0, 0, 0, 0);
    };
    let to8 = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    unsafe {
        (
            to8(color.redComponent()),
            to8(color.greenComponent()),
            to8(color.blueComponent()),
            to8(color.alphaComponent()),
        )
    }
}

/// The panes' colours come back in the display's space, not sRGB, so they are sampled
/// rather than assumed: pure red reads as rgba(234,51,35) on this display.
struct Refs {
    left: (u8, u8, u8, u8),
    right: (u8, u8, u8, u8),
}

impl Refs {
    fn name(&self, px: (u8, u8, u8, u8)) -> String {
        if px == self.left {
            "LEFT-PANE".into()
        } else if px == self.right {
            "RIGHT-PANE".into()
        } else {
            let (r, g, b, a) = px;
            format!("NOT-A-PANE rgba({r},{g},{b},{a})")
        }
    }
}

fn probe(mtm: MainThreadMarker, case: Case, label: &str) {
    let frame = NSRect::new(NSPoint::new(-9000.0, -9000.0), NSSize::new(W, H));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setTitlebarAppearsTransparent(true) };

    let split: Retained<ProbeSplit> = {
        let this = ProbeSplit::alloc(mtm).set_ivars(std::cell::Cell::new(case));
        unsafe { msg_send![super(this), initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, H))] }
    };
    split.setVertical(true);
    split.setDividerStyle(NSSplitViewDividerStyle::Thin);
    let left = ProbePane::new(mtm, 0);
    let right = ProbePane::new(mtm, 1);
    split.addSubview(&left);
    split.addSubview(&right);
    window.setContentView(Some(&split));
    split.adjustSubviews();
    split.setPosition_ofDividerAtIndex(W * 0.5, 0);
    split.layoutSubtreeIfNeeded();
    unsafe { split.setDelegate(Some(ProtocolObject::from_ref(&*split))) };
    split.layoutSubtreeIfNeeded();

    // Who owns a click? The split view means "divider drag"; a pane means the pane's own
    // mouseDown, which is what starts a window drag in the band.
    let owner = |x: f64, y_from_top: f64| -> String {
        // Flipped view: y grows downward from the top edge.
        let p = NSPoint::new(x, y_from_top);
        let in_super = split.convertPoint_toView(p, unsafe { split.superview() }.as_deref());
        match split.hitTest(in_super) {
            Some(v) if std::ptr::eq(&*v, &**&split as &NSView) => "DIVIDER".to_string(),
            Some(v) if std::ptr::eq(&*v, &*left as &NSView) => "left".to_string(),
            Some(v) if std::ptr::eq(&*v, &*right as &NSView) => "right".to_string(),
            Some(_) => "other".to_string(),
            None => "none".to_string(),
        }
    };
    let edge = W * 0.5;
    println!("who owns a click, by offset from the pane boundary:");
    for (label, y) in [("in the band  ", 24.0), ("below the band", H - 40.0)] {
        let row: Vec<String> = [-50.0, -6.0, -3.0, -1.0, 0.0, 1.0, 3.0, 6.0, 50.0]
            .iter()
            .map(|dx| format!("{dx:+.0}:{}", owner(edge + dx, y)))
            .collect();
        println!("  {label}: {}", row.join(" "));
    }

    let bounds = split.bounds();
    let Some(rep) = (unsafe { split.bitmapImageRepForCachingDisplayInRect(bounds) }) else {
        println!("{label}: no bitmap rep");
        return;
    };
    unsafe { split.cacheDisplayInRect_toBitmapImageRep(bounds, &rep) };

    let px_w = unsafe { rep.pixelsWide() };
    let px_h = unsafe { rep.pixelsHigh() };
    let scale = px_w as f64 / W;
    println!("\n=== {label} ===");
    println!("bitmap {px_w}x{px_h} px, backing scale {scale}");
    println!(
        "divider thickness (pt): {}, isFlipped {}",
        split.dividerThickness(),
        split.isFlipped()
    );
    let frames: Vec<String> = split
        .subviews()
        .iter()
        .map(|v| {
            let f = v.frame();
            format!("[x {:.1} w {:.1}]", f.origin.x, f.size.width)
        })
        .collect();
    println!("pane frames: {}", frames.join(" "));

    // Find the divider's x span on a scanline well below the band.
    let low_y = (px_h as f64 - 20.0 * scale) as isize;
    let refs = Refs {
        left: pixel(&rep, 10, low_y),
        right: pixel(&rep, px_w as isize - 10, low_y),
    };
    println!("pane colours sampled: left {:?}, right {:?}", refs.left, refs.right);
    let mut divider_xs: Vec<isize> = Vec::new();
    for x in 0..px_w as isize {
        let p = pixel(&rep, x, low_y);
        if p != refs.left && p != refs.right {
            divider_xs.push(x);
        }
    }
    match (divider_xs.first(), divider_xs.last()) {
        (Some(&a), Some(&b)) => {
            println!(
                "divider strip at y={low_y}: x {a}..={b} ({} px), colour {}",
                divider_xs.len(),
                refs.name(pixel(&rep, a, low_y))
            );
            // Walk that column top to bottom and report where the strip is painted.
            let x = a;
            let mut runs: Vec<(isize, isize, String)> = Vec::new();
            for y in 0..px_h as isize {
                let n = refs.name(pixel(&rep, x, y));
                match runs.last_mut() {
                    Some(last) if last.2 == n => last.1 = y,
                    _ => runs.push((y, y, n)),
                }
            }
            println!("column x={x}, top to bottom (y=0 is the window's top edge):");
            for (from, to, what) in runs {
                let pts_from_top = from as f64 / scale;
                println!("  y {from}..={to}  ({pts_from_top:.1} pt from top): {what}");
            }
        }
        _ => println!("no divider pixels found at y={low_y} — panes are flush"),
    }
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    probe(mtm, Case::AsShipped, "as shipped: AppKit draws the whole divider");
    probe(mtm, Case::TrimTop, "candidate A: drawDividerInRect: trimmed by the band");
    probe(mtm, Case::ZeroThickness, "candidate B: dividerThickness 0, panes flush");
    probe(
        mtm,
        Case::EffectiveRect,
        "candidate C: trimmed drawing + effectiveRect grab strip below the band",
    );
}
