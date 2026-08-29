//! Offscreen probe: what `MTPaneSplitView` actually paints, and who owns a click at the
//! boundary — the real class, with real `TerminalView` panes in it.
//!
//! This is the measurement W2-21 was decided on, kept pointed at the shipped class instead
//! of at the candidates it was written to choose between. Two questions, one command:
//!
//! 1. **the painted column** — walk the divider's own column from the window's top edge
//!    down and print where its colour changes. The change must land at the band a pane
//!    paints (`chrome_top / scale`), the band's share must match the header fill, and the
//!    rest must match the hairline. A transparent run anywhere is the bug this fixes: the
//!    window background showing through a strip that should be chrome.
//! 2. **click ownership** — `hitTest:` across the boundary. In the band no sample may
//!    resolve to the divider, or the header stops being draggable; below it, the divider
//!    has to own more than the one point it paints.
//!
//! The panes' pixels are *not* in the bitmap — a `CAMetalLayer` does not cache into an
//! `NSBitmapImageRep` — so the divider's x is computed from the pane frames rather than
//! found by colour, and the colours are printed alongside the theme's own so the display's
//! colour space cannot make a correct fix look like a failure.
//!
//! Throwaway, and no session is ever started: `start_clock` is not called, so no shell is
//! spawned. `Prohibited` activation policy and no window ordered front, so nothing appears
//! on screen and nothing steals focus.
//!
//! Run: `cargo run -p mt-shell --example divider_probe`

use objc2::MainThreadOnly;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBitmapImageRep,
    NSSplitView, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer, rgb_bytes};
use mt_shell::split::PaneSplitView;
use mt_shell::view::TerminalView;

const W: f64 = 900.0;
const H: f64 = 600.0;

/// The colour at one bitmap pixel, as 8-bit RGBA.
fn pixel(rep: &NSBitmapImageRep, x: isize, y: isize) -> (u8, u8, u8, u8) {
    let Some(color) = rep.colorAtX_y(x, y) else {
        return (0, 0, 0, 0);
    };
    let to8 = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    (
        to8(color.redComponent()),
        to8(color.greenComponent()),
        to8(color.blueComponent()),
        to8(color.alphaComponent()),
    )
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    // Offscreen, and `FullSizeContentView` because that is the shipped window: it is what
    // puts the split's top edge under the titlebar in the first place.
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
    window.setTitlebarAppearsTransparent(true);
    unsafe { window.setReleasedWhenClosed(false) };

    let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, H));
    let split = PaneSplitView::new(mtm, bounds, true);
    let panes: Vec<_> = (0..2)
        .map(|_| {
            let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("no renderer");
            TerminalView::new(mtm, bounds, renderer)
        })
        .collect();
    for pane in &panes {
        split.addSubview(pane);
    }
    window.setContentView(Some(&split));
    split.adjustSubviews();
    split.setPosition_ofDividerAtIndex(W * 0.5, 0);
    split.layoutSubtreeIfNeeded();

    let chrome = panes[0]
        .pane_chrome()
        .expect("a pane with no live borrow on it");
    println!("=== MTPaneSplitView, as shipped ===");
    println!(
        "divider thickness {:.1} pt · isFlipped {} · band {:.1} pt · cell {:.2} pt \
         (minimum pane {:.0} pt)",
        split.dividerThickness(),
        split.isFlipped(),
        chrome.band_points,
        chrome.cell_width_points,
        chrome.cell_width_points * 20.0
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

    // `split_placement` and `close_pane` reach a pane's parent through exactly this
    // downcast. A subclass answers `isKindOfClass:`, so neither needed changing when the
    // class did — measured rather than assumed, because both of those paths fail silently.
    let as_view: Retained<NSView> = Retained::into_super(Retained::into_super(split.clone()));
    println!(
        "a pane's parent still downcasts to NSSplitView: {} (want true)",
        as_view.downcast::<NSSplitView>().is_ok()
    );

    // Who owns a click? The split view means "divider drag"; a pane means the pane's own
    // `mouseDown`, which is what starts a window drag in the band.
    let owner = |x: f64, y_from_top: f64| -> String {
        // Flipped view: y grows downward from the top edge.
        let p = NSPoint::new(x, y_from_top);
        let in_super = split.convertPoint_toView(p, unsafe { split.superview() }.as_deref());
        let split_view: &NSView = &split;
        match split.hitTest(in_super) {
            Some(v) if std::ptr::eq(&*v, split_view) => "DIVIDER".to_string(),
            Some(v) if std::ptr::eq(&*v, &*panes[0] as &NSView) => "left".to_string(),
            Some(v) if std::ptr::eq(&*v, &*panes[1] as &NSView) => "right".to_string(),
            Some(_) => "other".to_string(),
            None => "none".to_string(),
        }
    };
    let edge = split.subviews().iter().next().map_or(W * 0.5, |left| {
        left.frame().origin.x + left.frame().size.width
    });
    println!("\nwho owns a click, by offset from the pane boundary:");
    for (label, y) in [
        ("in the band  ", chrome.band_points * 0.5),
        ("below the band", H - 40.0),
    ] {
        let row: Vec<String> = [-50.0, -6.0, -3.0, -1.0, 0.0, 1.0, 3.0, 6.0, 50.0]
            .iter()
            .map(|dx| format!("{dx:+.0}:{}", owner(edge + dx, y)))
            .collect();
        println!("  {label}: {}", row.join(" "));
    }
    println!("  want: nothing in the band, and a strip several points wide below it");

    let Some(rep) = split.bitmapImageRepForCachingDisplayInRect(split.bounds()) else {
        println!("no bitmap rep");
        return;
    };
    split.cacheDisplayInRect_toBitmapImageRep(split.bounds(), &rep);
    let px_w = rep.pixelsWide();
    let px_h = rep.pixelsHigh();
    let scale = px_w as f64 / W;
    println!("\nbitmap {px_w}x{px_h} px, backing scale {scale}");

    // The pane's *live* palette, which is what the divider reads: a machine whose settings
    // pick another theme paints neither of `default_theme`'s two colours.
    println!(
        "pane theme in sRGB: bg_up {:?}, line {:?} (shipped default {:?}/{:?}) — the bitmap \
         comes back in the display's space, so these are for comparison, not equality",
        rgb_bytes(chrome.theme.bg_up()),
        rgb_bytes(chrome.theme.line()),
        rgb_bytes(mt_core::default_theme().bg_up()),
        rgb_bytes(mt_core::default_theme().line())
    );

    // The divider's own column, computed from the frames: the panes are Metal-backed and
    // cache as nothing, so there is no "not a pane" colour to search for.
    let x = ((edge + split.dividerThickness() * 0.5) * scale) as isize;
    type PixelRun = (isize, isize, (u8, u8, u8, u8));
    let mut runs: Vec<PixelRun> = Vec::new();
    for y in 0..px_h {
        let px = pixel(&rep, x, y);
        match runs.last_mut() {
            Some(last) if last.2 == px => last.1 = y,
            _ => runs.push((y, y, px)),
        }
    }
    println!("\ncolumn x={x}, top to bottom (y=0 is the window's top edge):");
    for (from, to, (r, g, b, a)) in &runs {
        let pts = *from as f64 / scale;
        let note = if *a == 0 {
            "  <- TRANSPARENT: the window background shows through"
        } else {
            ""
        };
        println!("  y {from}..={to}  ({pts:.1} pt from top): rgba({r},{g},{b},{a}){note}");
    }
    println!(
        "want: two runs, changing colour at {:.1} pt — the band in the header fill, the \
         rest in the hairline",
        chrome.band_points
    );
    window.close();
}
