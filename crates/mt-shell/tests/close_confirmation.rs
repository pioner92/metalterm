//! Real AppKit/PTY coverage for close-confirmation policy and sheet state.
//!
//! `harness = false` keeps AppKit on the process main thread. Windows are offscreen and
//! the application has a prohibited activation policy, so the test cannot take focus.

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication,
    NSApplicationActivationPolicy, NSWindow, NSWindowOrderingMode, NSWindowStyleMask,
    NSWindowTabbingMode,
};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
use mt_shell::TerminalView;
use mt_shell::view::guard_failures;

fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

fn make_window(mtm: MainThreadMarker, title: &str) -> Retained<NSWindow> {
    let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
        mtm,
        NSRect::new(
            NSPoint::new(-12_000.0, -12_000.0),
            NSSize::new(900.0, 600.0),
        ),
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView,
    ));
    window.setTitle(&NSString::from_str(title));
    window.setTabbingMode(NSWindowTabbingMode::Preferred);
    window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn install_pane(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
    window: &NSWindow,
) -> Retained<TerminalView> {
    let renderer = Renderer::new(std::rc::Rc::clone(ctx), 2.0).expect("renderer");
    let size = window.contentLayoutRect().size;
    let view = TerminalView::new(mtm, NSRect::new(NSPoint::ZERO, size), renderer);
    mt_shell::window_background::install(&window, &view, mtm);
    window.makeFirstResponder(Some(&view));
    window.makeKeyAndOrderFront(None);
    view.start_clock();
    view.start_display_link();
    view
}

fn finish_sheet(window: &NSWindow, response: isize) -> bool {
    let Some(sheet) = window.attachedSheet() else {
        return false;
    };
    window.endSheet_returnCode(&sheet, response);
    pump(0.25);
    true
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("close_confirmation: test");
        }
        return;
    }

    mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
    mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("Metal device");
    let mut failures = Vec::new();
    let mut expect = |name: &str, ok: bool, detail: String| {
        println!("{} {name}: {detail}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures.push(format!("{name}: {detail}"));
        }
    };

    // An ordinary prompt is safe: the default policy must add no sheet or close latency.
    let idle = make_window(mtm, "idle");
    let _idle_pane = install_pane(mtm, &ctx, &idle);
    pump(0.8);
    idle.performClose(None);
    pump(0.25);
    expect(
        "an idle shell closes without confirmation",
        !idle.isVisible() && idle.attachedSheet().is_none(),
        format!(
            "visible {}, attached sheet {}",
            idle.isVisible(),
            idle.attachedSheet().is_some()
        ),
    );

    // MT_INPUT is consumed synchronously while the session starts. It gives this probe a
    // real foreground process group without synthesising key events or touching pasteboard.
    unsafe { std::env::set_var("MT_INPUT", "sleep 20\\n") };
    let running = make_window(mtm, "running");
    let _running_pane = install_pane(mtm, &ctx, &running);
    unsafe { std::env::remove_var("MT_INPUT") };
    pump(1.0);
    running.performClose(None);
    pump(0.25);
    expect(
        "a foreground process opens a close sheet",
        running.isVisible() && running.attachedSheet().is_some(),
        format!(
            "visible {}, attached sheet {}",
            running.isVisible(),
            running.attachedSheet().is_some()
        ),
    );
    let cancelled = finish_sheet(&running, NSAlertSecondButtonReturn);
    expect(
        "Cancel preserves the running terminal and clears the pending sheet",
        cancelled && running.isVisible() && running.attachedSheet().is_none(),
        format!(
            "finished {cancelled}, visible {}, attached sheet {}",
            running.isVisible(),
            running.attachedSheet().is_some()
        ),
    );
    running.performClose(None);
    pump(0.25);
    let confirmed = finish_sheet(&running, NSAlertFirstButtonReturn);
    pump(0.4);
    expect(
        "confirming the second request closes the running terminal",
        confirmed && !running.isVisible(),
        format!("finished {confirmed}, visible {}", running.isVisible()),
    );

    // Under the default policy, two idle native tabs still form one destructive window
    // close. It gets exactly one sheet, and Cancel/Confirm must cover the whole group.
    let tab_one = make_window(mtm, "tab-one");
    tab_one.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let tab_one_pane = install_pane(mtm, &ctx, &tab_one);
    tab_one.setTabbingMode(NSWindowTabbingMode::Preferred);
    let tab_two = make_window(mtm, "tab-two");
    tab_one.addTabbedWindow_ordered(&tab_two, NSWindowOrderingMode::Above);
    let _tab_two_pane = install_pane(mtm, &ctx, &tab_two);
    pump(0.5);
    let _: () = unsafe {
        msg_send![
            &*tab_one_pane,
            closeWindow: std::ptr::null::<AnyObject>()
        ]
    };
    pump(0.25);
    let group_anchor = tab_one
        .tabGroup()
        .and_then(|group| group.selectedWindow())
        .unwrap_or_else(|| tab_one.clone());
    expect(
        "a two-tab idle window gets one group confirmation",
        tab_one.isVisible() && tab_two.isVisible() && group_anchor.attachedSheet().is_some(),
        format!(
            "tabs visible {}/{}, attached sheet {}",
            tab_one.isVisible(),
            tab_two.isVisible(),
            group_anchor.attachedSheet().is_some()
        ),
    );
    let group_cancelled = finish_sheet(&group_anchor, NSAlertSecondButtonReturn);
    expect(
        "cancelling a group close preserves both tabs",
        group_cancelled && tab_one.isVisible() && tab_two.isVisible(),
        format!(
            "finished {group_cancelled}, tabs visible {}/{}",
            tab_one.isVisible(),
            tab_two.isVisible()
        ),
    );
    let _: () = unsafe {
        msg_send![
            &*tab_one_pane,
            closeWindow: std::ptr::null::<AnyObject>()
        ]
    };
    pump(0.25);
    let group_confirmed = finish_sheet(&group_anchor, NSAlertFirstButtonReturn);
    pump(0.4);
    expect(
        "confirming a group close removes both tabs",
        group_confirmed && !tab_one.isVisible() && !tab_two.isVisible(),
        format!(
            "finished {group_confirmed}, tabs visible {}/{}",
            tab_one.isVisible(),
            tab_two.isVisible()
        ),
    );
    expect(
        "all close callbacks stayed inside the Objective-C guard",
        guard_failures() == 0,
        format!("{} guard failures", guard_failures()),
    );

    if failures.is_empty() {
        println!("\nclose confirmation: idle, running, cancel and grouped close all passed");
    } else {
        eprintln!("\nclose confirmation: {} failed", failures.len());
        for failure in failures {
            eprintln!("  - {failure}");
        }
        std::process::exit(1);
    }
}
