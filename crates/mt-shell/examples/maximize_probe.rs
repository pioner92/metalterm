//! Offscreen probe: what `⌘⇧↩` costs, and whether the layout it took away comes back
//! exactly — through the real `MTPaneSplitView`, real `TerminalView` panes and real shells.
//!
//! The arithmetic is unit-tested (`view.rs`: `a_maximize_gives_one_pane_the_whole_split`,
//! `the_restore_is_exact_rather_than_even`). What no unit test can reach is the half that
//! only AppKit knows: whether `setPosition:ofDividerAtIndex:` really clamps the way those
//! tests model it, whether the walk up through a *nested* split finds both levels, and what
//! one toggle costs when every pane it resizes has a live session behind it.
//!
//! The tree is what two `⌘D`s build — an outer split holding a pane and an inner split —
//! and the pane it maximizes is two levels down, so both levels have to give way. The
//! dividers are deliberately uneven, and not by the same ratio twice (30/70 outside, 35/65
//! inside): an even layout would come back right even from a restore that recomputed it.
//!
//! The selector is the one the menu item sends, so this measures the shipped path and not a
//! private copy of it.
//!
//! Real sessions, unlike `divider_probe`: `start_clock` spawns a shell per pane, because the
//! cost being measured *is* the resize — `TIOCSWINSZ`, the rewrap, and the renderer's own
//! regrid. The window is closed at the end, which hangs up on all three.
//!
//! `Prohibited` activation policy and a window parked off screen, so nothing appears and
//! nothing steals focus.
//!
//! Run: `cargo run -p mt-shell --example maximize_probe`

use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSSplitView, NSView,
    NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
use mt_shell::split::PaneSplitView;
use mt_shell::view::TerminalView;

const W: f64 = 1240.0;
const H: f64 = 772.0;

/// Pane widths along the split, in points.
fn widths(split: &NSSplitView) -> Vec<f64> {
    split
        .subviews()
        .iter()
        .map(|view| view.frame().size.width)
        .collect()
}

fn show(what: &str, outer: &NSSplitView, inner: &NSSplitView) {
    let fmt = |ws: Vec<f64>| {
        ws.iter()
            .map(|w| format!("{w:.2}"))
            .collect::<Vec<_>>()
            .join(" | ")
    };
    println!(
        "  {what:<22} outer [{}]   inner [{}]",
        fmt(widths(outer)),
        fmt(widths(inner))
    );
}

/// Lets the delayed model pump and the spawn settle. A measurement taken before the
/// shells exist is a measurement of an empty grid.
fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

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
    let pane = |mtm: MainThreadMarker| {
        let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("no renderer");
        TerminalView::new(mtm, bounds, renderer)
    };
    let left = pane(mtm);
    let middle = pane(mtm);
    let right = pane(mtm);

    let outer = PaneSplitView::new(mtm, bounds, true);
    let inner = PaneSplitView::new(mtm, bounds, true);
    outer.addSubview(&left);
    outer.addSubview(&inner);
    inner.addSubview(&middle);
    inner.addSubview(&right);
    window.setContentView(Some(&outer));

    let outer_split: &NSSplitView = &outer;
    let inner_split: &NSSplitView = &inner;
    outer.adjustSubviews();
    inner.adjustSubviews();
    // Deliberately uneven, and not the same ratio twice: a restore that recomputed an even
    // layout would pass against 50/50 and fail here. Both are inside the 20-column minimum
    // with room to spare, so what comes back is the layout and not the clamp.
    outer.setPosition_ofDividerAtIndex(W * 0.3, 0);
    let inner_width = inner_split.bounds().size.width;
    inner.setPosition_ofDividerAtIndex(inner_width * 0.35, 0);
    outer.layoutSubtreeIfNeeded();

    for view in [&left, &middle, &right] {
        view.start_clock();
    }
    // The shells, and the first pumps that read them.
    pump(0.6);

    let chrome = middle.pane_chrome().expect("no live borrow on a pane");
    println!("=== ⌘⇧↩, on the tree two ⌘Ds build ===");
    println!(
        "window {W:.0}x{H:.0} pt · divider {:.1} pt · minimum pane {:.0} pt (20 columns)",
        outer_split.dividerThickness(),
        chrome.cell_width_points * 20.0
    );
    // Whether the shells really are behind these panes, rather than assumed to be. `pgrep`
    // never matches itself, so this is the sessions and nothing else: it must read 3.
    let children = std::process::Command::new("pgrep")
        .args(["-P", &std::process::id().to_string()])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).lines().count())
        .unwrap_or(0);
    println!("live child shells: {children} (want 3, one per pane)");
    println!("\nthe pane being maximized is the middle one, two splits down:");
    let before = (widths(outer_split), widths(inner_split));
    show("before", outer_split, inner_split);

    let toggle = |view: &Retained<TerminalView>| -> f64 {
        let started = Instant::now();
        // The selector the Window menu item sends, not a private copy of it.
        let _: () =
            unsafe { msg_send![&**view, toggleMaximizePane: std::ptr::null::<AnyObject>()] };
        started.elapsed().as_secs_f64() * 1e3
    };

    let mut out = Vec::new();
    let mut back = Vec::new();
    for round in 0..7 {
        out.push(toggle(&middle));
        if round == 0 {
            show("maximized", outer_split, inner_split);
            let survivors: Vec<String> = [&left, &middle, &right]
                .iter()
                .map(|p| {
                    let view: &NSView = p;
                    format!("{:.0}", view.frame().size.width)
                })
                .collect();
            println!(
                "  pane widths in points: [{}] — a zero-width pane never reaches \
                 `resize_drawable`'s one-pixel floor, so its child is never told",
                survivors.join(" ")
            );
            // What the maximized pane's session is asked to reflow to, and back from.
            let columns = |points: f64| (points / chrome.cell_width_points).floor();
            println!(
                "  the maximized pane's grid goes {} columns -> {} and back",
                columns(before.1[0]),
                columns(1238.0)
            );
        }
        back.push(toggle(&middle));
        if round == 0 {
            show("restored", outer_split, inner_split);
        }
    }

    let after = (widths(outer_split), widths(inner_split));
    let drift = |a: &[f64], b: &[f64]| -> f64 {
        a.iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0f64, f64::max)
    };
    println!(
        "\nlargest drift after 7 round trips: outer {:.3e} pt, inner {:.3e} pt (want 0)",
        drift(&before.0, &after.0),
        drift(&before.1, &after.1)
    );

    let low = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        (v[0], v[v.len() / 2])
    };
    let (out_min, out_med) = low(out);
    let (back_min, back_med) = low(back);
    println!(
        "one maximize: {out_min:.2} ms min, {out_med:.2} ms median · one restore: \
         {back_min:.2} ms min, {back_med:.2} ms median"
    );
    println!(
        "that covers both splits' divider moves, every `setFrameSize:` they cause, and the \
         resize each one puts through the renderer and the pty"
    );

    // `⌘⇧↩` on a *second* pane while the first still holds the tab. `⌘]` reaches a pane
    // collapsed to nothing, so this is one keystroke away, and it is how a pane ends up
    // holding the collapsed layout as the thing it restores to.
    println!("\n=== ⌘⇧↩ on a second pane while the first is still maximized ===");
    toggle(&middle);
    show("middle maximized", outer_split, inner_split);
    toggle(&left);
    show("then left", outer_split, inner_split);
    toggle(&left);
    show("left back", outer_split, inner_split);
    let ended = (widths(outer_split), widths(inner_split));
    println!(
        "  drift from the layout at the start: outer {:.3e} pt, inner {:.3e} pt (want 0 — \
         before the fix this landed on the collapsed layout instead)",
        drift(&before.0, &ended.0),
        drift(&before.1, &ended.1)
    );

    window.close();
    // Lets the teardown's SIGHUP land before the process goes.
    pump(0.3);
}
