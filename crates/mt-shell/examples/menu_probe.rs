//! Offscreen probe: the menu bar as AppKit actually builds it, and whether every item in
//! it reaches something.
//!
//! `menu.rs` can test its own table without a main thread, and that catches a wrong chord
//! or an unknown selector name. It cannot catch the failure this file exists for: an item
//! with no target whose action nothing on the responder chain answers is *disabled*, and a
//! disabled item looks exactly like an item nobody has selected yet. Split Left, Split
//! Right, the maximize toggle, Close Tab and Close Window are all that shape.
//!
//! So: install the real menu, put a real terminal window up, let AppKit run its own
//! validation pass (`NSMenu::update`), and print what each item came out as. Then close the
//! window and run it again — with no terminal on the chain, the pane commands must go grey
//! and the application-wide ones must not.
//!
//! Last, Split Left and Split Down: send the menu's own selectors and read both subview
//! order and split orientation back.
//!
//! `Prohibited` activation policy and a window parked off screen. Nothing appears, and no
//! keystroke is synthesised anywhere in it.
//!
//! Run: `cargo run -p mt-shell --example menu_probe`

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEventModifierFlags,
    NSSplitView, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
use mt_shell::view::TerminalView;

/// `⌘` and whatever else the item asks for, in the order a menu draws them.
fn chord(mask: NSEventModifierFlags, key: &str) -> String {
    if key.is_empty() {
        return "—".to_string();
    }
    let mut out = String::new();
    if mask.contains(NSEventModifierFlags::Control) {
        out.push('⌃');
    }
    if mask.contains(NSEventModifierFlags::Option) {
        out.push('⌥');
    }
    if mask.contains(NSEventModifierFlags::Shift) {
        out.push('⇧');
    }
    if mask.contains(NSEventModifierFlags::Command) {
        out.push('⌘');
    }
    out.push_str(match key {
        "\r" => "↩",
        "\t" => "⇥",
        other => other,
    });
    out
}

/// Prints the bar. `pane` is asked, item by item, whether it answers the action — which is
/// the question that matters and the one `isEnabled` cannot answer here: this app is
/// `Prohibited`, so it never becomes active, so there is no key window, so AppKit's own
/// validation finds an empty responder chain and greys *everything* on it, `copy:` and
/// `performClose:` included. `respondsToSelector:` is the first half of that same
/// validation, and it is the half a typo'd selector name breaks.
fn dump(app: &NSApplication, what: &str, pane: Option<&TerminalView>) {
    println!("\n=== the menu bar {what} ===");
    let Some(bar) = app.mainMenu() else {
        println!("no main menu at all");
        return;
    };
    for holder in bar.itemArray().iter() {
        let Some(menu) = holder.submenu() else {
            continue;
        };
        // What AppKit does before it draws a menu: ask every item whether it is live.
        menu.update();
        println!("{}", menu.title());
        for item in menu.itemArray().iter() {
            if item.isSeparatorItem() {
                continue;
            }
            let Some(action) = item.action() else {
                println!("  {:<30} no action at all", item.title().to_string());
                continue;
            };
            // The chain as AppKit walks it: the first responder, then its window. Both,
            // because `performMiniaturize:` and `performClose:` are the window's and a
            // pane answering only the second of those is exactly the shipped design.
            let answered = match (pane, item.target()) {
                (_, Some(target)) => format!("target {}", target.class().name().to_string_lossy()),
                (Some(pane), None) if pane.respondsToSelector(action) => "the pane".to_string(),
                (Some(pane), None)
                    if pane
                        .window()
                        .is_some_and(|window| window.respondsToSelector(action)) =>
                {
                    "its window".to_string()
                }
                // And the last link, which is where `hide:` and `terminate:` are answered.
                (_, None) if app.respondsToSelector(action) => "the application".to_string(),
                (Some(_), None) => "NOBODY".to_string(),
                (None, None) => "no pane to ask".to_string(),
            };
            println!(
                "  {:<30} {:<5} enabled {:<5} answered by {answered}",
                item.title().to_string(),
                chord(
                    item.keyEquivalentModifierMask(),
                    &item.keyEquivalent().to_string()
                ),
                item.isEnabled(),
            );
        }
    }
}

fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    mt_shell::menu::install(mtm, &app);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let frame = NSRect::new(NSPoint::new(-9000.0, -9000.0), NSSize::new(900.0, 600.0));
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
    unsafe { window.setReleasedWhenClosed(false) };
    let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 600.0));
    let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("no renderer");
    let pane = TerminalView::new(mtm, bounds, renderer);
    window.setContentView(Some(&pane));
    window.makeFirstResponder(Some(&pane));
    window.makeKeyAndOrderFront(None);
    pump(0.3);

    dump(&app, "with a terminal on the responder chain", Some(&pane));
    println!(
        "want: no NOBODY anywhere — Split Right ⌘D, Split Down ⌘⇧D, the opposite \
         directions with no chord, Toggle \
         Maximize Active Pane ⌘⇧↩, Close ⌘W, Close Tab ⌥⌘W and Close Window ⇧⌘W all \
         answered by the pane; Close All Windows ⌥⇧⌘W by MTMenuTarget"
    );

    // Split Left, through the selector the menu item carries.
    println!("\n=== Split Left ===");
    let pane_view: &NSView = &pane;
    let _: () = unsafe { msg_send![&*pane, splitLeft: std::ptr::null::<AnyObject>()] };
    // SAFETY: main thread, and reading the view tree mutates nothing.
    let parent = unsafe { pane_view.superview() };
    match parent.and_then(|view| view.downcast::<NSSplitView>().ok()) {
        Some(split) => {
            let order: Vec<&str> = split
                .subviews()
                .iter()
                .map(|sub| {
                    if std::ptr::eq(&*sub, pane_view) {
                        "the pane that was split"
                    } else {
                        "the new pane"
                    }
                })
                .collect();
            println!("  subviews, left to right: {order:?}");
            println!("  want the new pane first — that is the whole of what Split Left means");
        }
        None => println!("  the pane has no split parent: the split did not happen"),
    }

    // Split Down subdivides the same pane on the other axis rather than replacing the
    // vertical split around it.
    println!("\n=== Split Down ===");
    let _: () = unsafe { msg_send![&*pane, splitDown: std::ptr::null::<AnyObject>()] };
    let parent = unsafe { pane_view.superview() };
    match parent.and_then(|view| view.downcast::<NSSplitView>().ok()) {
        Some(split) => {
            println!("  isVertical {} (want false)", split.isVertical());
            let order: Vec<&str> = split
                .subviews()
                .iter()
                .map(|sub| {
                    if std::ptr::eq(&*sub, pane_view) {
                        "the pane that was split"
                    } else {
                        "the new pane"
                    }
                })
                .collect();
            println!("  subviews, top to bottom: {order:?}");
            println!("  want the existing pane first and the new pane below it");
        }
        None => println!("  the pane has no split parent: the split did not happen"),
    }

    window.close();
    pump(0.3);
    dump(&app, "with no terminal window left", None);
    println!(
        "want: New Tab and Close All Windows grey — the two `validateMenuItem:` answers \
         for — while Settings and New Window stay live, which is what an explicit target \
         is for"
    );
    // Keeps the window alive to the end, since Rust owns it and nothing else does.
    let _: Retained<NSWindow> = window;
}
