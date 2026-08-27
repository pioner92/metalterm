//! Offscreen probe: does `⌥⌘W` / `⇧⌘W` take every shell down with the window, or leave one
//! running where nothing can see it?
//!
//! That is the failure these two commands are most likely to have, because it is invisible:
//! a pane out of the view tree but still on `app::LIVE_VIEWS` keeps its `Session`, keeps its
//! child, and stops draining the pty (7d0b59c). `⌘W` was measured against it when it went
//! in; Close Tab and Close Window close *several* panes at once and had not been.
//!
//! So the reading is the process table. Two windows in one tab group and a third on its
//! own, five shells between them:
//!
//! * `closeWindow:` on a pane of the first — the group goes, three shells with it;
//! * `closeTab:` on a pane of the third — the last two.
//!
//! Both are sent as the selectors the menu items carry, so this is the shipped path.
//!
//! `Prohibited` activation policy and windows parked off screen: nothing appears, and no
//! keystroke is synthesised.
//!
//! Run: `cargo run -p mt-shell --example close_family_probe`

use objc2::MainThreadOnly;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow,
    NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
use mt_shell::view::TerminalView;

/// Shells this process is the parent of. `pgrep` never matches itself, so this is the
/// sessions and nothing else.
fn live_shells() -> usize {
    std::process::Command::new("pgrep")
        .args(["-P", &std::process::id().to_string()])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).lines().count())
        .unwrap_or(usize::MAX)
}

fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

fn main() {
    // This probe verifies teardown, not alert UI. Keep its five idle shells on the direct
    // path even though the shipped default now protects multi-tab window closes.
    let mut settings = mt_core::settings::Settings::default();
    settings.set(
        mt_core::Field::WindowConfirmClose,
        &mt_core::Value::Text(String::from("never")),
    );
    mt_gpu::settings_store::replace_for_tests(settings);
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 600.0));
    // A window the same shape `app::make_window` builds: a group only forms between windows
    // agreeing on the tabbing identifier and the style mask.
    let build = |title: &str| -> (Retained<NSWindow>, Retained<TerminalView>) {
        let frame = NSRect::new(NSPoint::new(-9000.0, -9000.0), NSSize::new(900.0, 600.0));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str(title));
        window.setTabbingMode(NSWindowTabbingMode::Preferred);
        window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
        unsafe { window.setReleasedWhenClosed(false) };
        let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("no renderer");
        let pane = TerminalView::new(mtm, bounds, renderer);
        window.setContentView(Some(&pane));
        window.makeFirstResponder(Some(&pane));
        // Exactly what `app::open_window` does, and for the reason it documents: shown in
        // `.preferred`, AppKit folds a new window into whatever `metalterm-terminal` group
        // is already up. Measured here first — without this the third window joined the
        // other two's group and `⇧⌘W` correctly took all five shells down, which looks
        // like a bug in Close Window and is a bug in the probe.
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        window.makeKeyAndOrderFront(None);
        window.setTabbingMode(NSWindowTabbingMode::Preferred);
        pane.start_clock();
        (window, pane)
    };

    let (first, first_pane) = build("tab-one");
    let (second, _second_pane) = build("tab-two");
    first.addTabbedWindow_ordered(&second, NSWindowOrderingMode::Above);
    let (third, third_pane) = build("window-two");
    // Two panes each in the first and third, one in the second: five shells.
    for pane in [&first_pane, &third_pane] {
        let _: () = unsafe { msg_send![&**pane, splitRight: std::ptr::null::<AnyObject>()] };
    }
    pump(0.8);

    println!("=== the ⌘W family, counted in the process table ===");
    println!(
        "two tabs (2 panes + 1 pane) and a separate window (2 panes): {} shells",
        live_shells()
    );

    // ⇧⌘W: this window and every tab in its group.
    let _: () = unsafe { msg_send![&*first_pane, closeWindow: std::ptr::null::<AnyObject>()] };
    pump(0.8);
    println!(
        "after Close Window ⇧⌘W on a pane of the first tab: {} shells (want 2), \
         tab-one visible {}, tab-two visible {}",
        live_shells(),
        first.isVisible(),
        second.isVisible()
    );

    // ⌥⌘W: the whole tab, however many panes are in it.
    let _: () = unsafe { msg_send![&*third_pane, closeTab: std::ptr::null::<AnyObject>()] };
    pump(0.8);
    println!(
        "after Close Tab ⌥⌘W on a pane of the separate window: {} shells (want 0), \
         window-two visible {}",
        live_shells(),
        third.isVisible()
    );
    println!("any shell left here is one nothing on screen can reach — that is the bug");
}
