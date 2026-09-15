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
            // This suite asserts close-policy and sheet ownership only. Keep its many
            // concurrently retained fixtures compact without changing any resize/grid
            // workload that belongs to the geometry suites.
            NSSize::new(400.0, 240.0),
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
    mt_shell::window_background::install(window, &view, mtm);
    window.makeFirstResponder(Some(&view));
    window.makeKeyAndOrderFront(None);
    view.start_clock();
    view.start_display_link();
    view
}

fn append_pane(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
    window: &NSWindow,
    title: &str,
) -> Retained<TerminalView> {
    let renderer = Renderer::new(std::rc::Rc::clone(ctx), 2.0).expect("renderer");
    let size = window.contentLayoutRect().size;
    let view = TerminalView::new(mtm, NSRect::new(NSPoint::ZERO, size), renderer);
    assert!(mt_shell::window_background::append_tab(
        window, &view, mtm, title,
    ));
    window.makeFirstResponder(Some(&view));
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

    // A custom-tab confirmation is authorized for one stable identity, but the tab set
    // can change while the sheet is open. If the target becomes the sole survivor, the
    // authorization must close its window; if the target itself vanished, it must never
    // transfer to the remaining tab.
    let mut always = mt_core::settings::Settings::default();
    always.set(
        mt_core::Field::WindowConfirmClose,
        &mt_core::Value::Text(String::from("always")),
    );
    mt_gpu::settings_store::replace_for_tests(always);

    let duplicate_request = make_window(mtm, "duplicate-request");
    duplicate_request.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let duplicate_a = install_pane(mtm, &ctx, &duplicate_request);
    let duplicate_b = append_pane(mtm, &ctx, &duplicate_request, "duplicate-b");
    mt_shell::window_background::request_tab_close_for_probe(&duplicate_request, 0);
    pump(0.25);
    let first_sheet = duplicate_request.attachedSheet();
    let count_under_sheet = mt_shell::window_background::tab_count(&duplicate_request);
    let opened_under_sheet = mt_shell::app::open_tab_for_probe(&duplicate_request);
    mt_shell::window_background::request_tab_close_for_probe(&duplicate_request, 0);
    mt_shell::window_background::request_tab_close_for_probe(&duplicate_request, 1);
    pump(0.25);
    let still_one_sheet = first_sheet.as_ref().is_some_and(|first| {
        duplicate_request
            .attachedSheet()
            .as_ref()
            .is_some_and(|current| std::ptr::eq(&**first, &**current))
    });
    let duplicate_cancelled = finish_sheet(&duplicate_request, NSAlertSecondButtonReturn);
    expect(
        "duplicate close requests reuse one sheet and Cancel preserves every stable tab",
        still_one_sheet
            && !opened_under_sheet
            && count_under_sheet == mt_shell::window_background::tab_count(&duplicate_request)
            && duplicate_cancelled
            && duplicate_request.attachedSheet().is_none()
            && duplicate_request.isVisible()
            && mt_shell::window_background::tab_count(&duplicate_request) == 2
            && duplicate_a.window().is_some()
            && duplicate_b.window().is_some(),
        format!(
            "same_sheet={still_one_sheet}, opened_under_sheet={opened_under_sheet}, count_before={count_under_sheet}, cancelled={duplicate_cancelled}, visible={}, count={}",
            duplicate_request.isVisible(),
            mt_shell::window_background::tab_count(&duplicate_request),
        ),
    );
    duplicate_request.close();

    let sole_gains_neighbour = make_window(mtm, "sole-gains-neighbour");
    sole_gains_neighbour.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let sole_gains_a = install_pane(mtm, &ctx, &sole_gains_neighbour);
    mt_shell::window_background::request_tab_close_for_probe(&sole_gains_neighbour, 0);
    pump(0.25);
    let sole_gains_sheet = sole_gains_neighbour.attachedSheet().is_some();
    let sole_gains_b = append_pane(mtm, &ctx, &sole_gains_neighbour, "later-b");
    let sole_gains_confirmed = finish_sheet(&sole_gains_neighbour, NSAlertFirstButtonReturn);
    pump(0.25);
    expect(
        "a sole-tab confirmation keeps its stable scope when a new tab appears",
        sole_gains_sheet
            && sole_gains_confirmed
            && sole_gains_a.window().is_none()
            && sole_gains_b.window().is_some()
            && sole_gains_neighbour.isVisible()
            && mt_shell::window_background::tab_count(&sole_gains_neighbour) == 1,
        format!(
            "sheet={sole_gains_sheet}, confirmed={sole_gains_confirmed}, visible={}, count={}",
            sole_gains_neighbour.isVisible(),
            mt_shell::window_background::tab_count(&sole_gains_neighbour),
        ),
    );
    sole_gains_neighbour.close();

    let stale_sole = make_window(mtm, "stale-sole");
    stale_sole.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let stale_sole_a = install_pane(mtm, &ctx, &stale_sole);
    mt_shell::window_background::request_tab_close_for_probe(&stale_sole, 0);
    pump(0.25);
    let stale_sole_sheet = stale_sole.attachedSheet().is_some();
    let stale_sole_b = append_pane(mtm, &ctx, &stale_sole, "later-survivor");
    let stale_sole_target_closed = mt_shell::window_background::close_tab_for_probe(&stale_sole, 0);
    let stale_sole_confirmed = finish_sheet(&stale_sole, NSAlertFirstButtonReturn);
    pump(0.25);
    expect(
        "a vanished sole-tab target cannot transfer its confirmation to a later tab",
        stale_sole_sheet
            && stale_sole_target_closed
            && stale_sole_confirmed
            && stale_sole_a.window().is_none()
            && stale_sole_b.window().is_some()
            && stale_sole.isVisible()
            && mt_shell::window_background::tab_count(&stale_sole) == 1,
        format!(
            "sheet={stale_sole_sheet}, target_closed={stale_sole_target_closed}, confirmed={stale_sole_confirmed}, visible={}, count={}",
            stale_sole.isVisible(),
            mt_shell::window_background::tab_count(&stale_sole),
        ),
    );
    stale_sole.close();

    let sole_target = make_window(mtm, "sole-target");
    sole_target.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let _sole_a = install_pane(mtm, &ctx, &sole_target);
    let sole_b = append_pane(mtm, &ctx, &sole_target, "sole-neighbour");
    mt_shell::window_background::request_tab_close_for_probe(&sole_target, 0);
    pump(0.25);
    let sole_sheet = sole_target.attachedSheet().is_some();
    let neighbour_closed = mt_shell::window_background::close_tab_for_probe(&sole_target, 1);
    let sole_confirmed = finish_sheet(&sole_target, NSAlertFirstButtonReturn);
    pump(0.25);
    expect(
        "an authorized tab close closes the window when its last neighbour disappears",
        sole_sheet
            && neighbour_closed
            && sole_b.window().is_none()
            && sole_confirmed
            && !sole_target.isVisible(),
        format!(
            "sheet={sole_sheet}, neighbour_closed={neighbour_closed}, confirmed={sole_confirmed}, visible={}, count={}",
            sole_target.isVisible(),
            mt_shell::window_background::tab_count(&sole_target),
        ),
    );

    let vanished_target = make_window(mtm, "vanished-target");
    vanished_target.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let vanished_a = install_pane(mtm, &ctx, &vanished_target);
    let vanished_b = append_pane(mtm, &ctx, &vanished_target, "survivor");
    mt_shell::window_background::request_tab_close_for_probe(&vanished_target, 0);
    pump(0.25);
    let vanished_sheet = vanished_target.attachedSheet().is_some();
    let target_closed = mt_shell::window_background::close_tab_for_probe(&vanished_target, 0);
    let vanished_confirmed = finish_sheet(&vanished_target, NSAlertFirstButtonReturn);
    pump(0.25);
    expect(
        "a vanished confirmed target cannot transfer its close to the survivor",
        vanished_sheet
            && target_closed
            && vanished_a.window().is_none()
            && vanished_confirmed
            && vanished_target.isVisible()
            && mt_shell::window_background::tab_count(&vanished_target) == 1
            && vanished_b.window().is_some(),
        format!(
            "sheet={vanished_sheet}, target_closed={target_closed}, confirmed={vanished_confirmed}, visible={}, count={}",
            vanished_target.isVisible(),
            mt_shell::window_background::tab_count(&vanished_target),
        ),
    );
    vanished_target.close();

    let batch_last = make_window(mtm, "batch-selected");
    batch_last.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let batch_a = install_pane(mtm, &ctx, &batch_last);
    let _batch_b = append_pane(mtm, &ctx, &batch_last, "batch-b");
    let _batch_c = append_pane(mtm, &ctx, &batch_last, "batch-c");
    assert!(mt_shell::window_background::select_tab(&batch_last, 0));
    mt_shell::window_background::request_other_tabs_close_for_probe(&batch_last);
    pump(0.25);
    let batch_sheet = batch_last.attachedSheet().is_some();
    let selected_closed = mt_shell::window_background::close_tab_for_probe(&batch_last, 0);
    let batch_confirmed = finish_sheet(&batch_last, NSAlertFirstButtonReturn);
    pump(0.25);
    expect(
        "an authorized Close Other Tabs batch closes all captured last survivors",
        batch_sheet
            && selected_closed
            && batch_a.window().is_none()
            && batch_confirmed
            && !batch_last.isVisible(),
        format!(
            "sheet={batch_sheet}, selected_closed={selected_closed}, confirmed={batch_confirmed}, visible={}, count={}",
            batch_last.isVisible(),
            mt_shell::window_background::tab_count(&batch_last),
        ),
    );

    let later_tab = make_window(mtm, "batch-keep-a");
    later_tab.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let later_a = install_pane(mtm, &ctx, &later_tab);
    let later_b = append_pane(mtm, &ctx, &later_tab, "batch-remove-b");
    let later_c = append_pane(mtm, &ctx, &later_tab, "batch-remove-c");
    assert!(mt_shell::window_background::select_tab(&later_tab, 0));
    mt_shell::window_background::request_other_tabs_close_for_probe(&later_tab);
    pump(0.25);
    let later_sheet = later_tab.attachedSheet().is_some();
    let later_d = append_pane(mtm, &ctx, &later_tab, "batch-new-d");
    let later_confirmed = finish_sheet(&later_tab, NSAlertFirstButtonReturn);
    pump(0.25);
    let later_header = mt_shell::window_background::tab_header_snapshot(&later_tab);
    expect(
        "Close Other Tabs never consumes a tab created after its confirmation opened",
        later_sheet
            && later_confirmed
            && later_tab.isVisible()
            && mt_shell::window_background::tab_count(&later_tab) == 2
            && later_b.window().is_none()
            && later_c.window().is_none()
            && later_a
                .window()
                .is_some_and(|owner| owner.windowNumber() == later_tab.windowNumber())
            && later_d.window().is_some()
            && later_d
                .window()
                .is_some_and(|owner| owner.windowNumber() == later_tab.windowNumber()),
        format!(
            "sheet={later_sheet}, confirmed={later_confirmed}, visible={}, count={}, labels={:?}",
            later_tab.isVisible(),
            mt_shell::window_background::tab_count(&later_tab),
            later_header.labels,
        ),
    );
    later_tab.close();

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
