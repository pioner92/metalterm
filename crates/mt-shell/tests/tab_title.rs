//! End-to-end custom-tab ownership in one real AppKit window.
//!
//! `harness = false`: AppKit is main-thread only, while libtest would run tests on worker
//! threads. The window is parked offscreen under a prohibited activation policy.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBitmapImageFileType, NSBitmapImageRep, NSEvent,
    NSEventMask, NSEventModifierFlags, NSEventType, NSMenuItem, NSSplitView, NSWindow,
    NSWindowButton, NSWindowStyleMask, NSWindowTabbingMode, NSWindowTitleVisibility, NSWorkspace,
    NSWorkspaceScreensDidWakeNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSDefaultRunLoopMode, NSDictionary, NSNotFound, NSObjectProtocol,
    NSPoint, NSRange, NSRect, NSRunLoop, NSSize, NSString,
};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
use mt_shell::TerminalView;
use mt_shell::view::guard_failures;

#[path = "tab_title/drag_and_overflow.rs"]
mod drag_and_overflow;
#[path = "tab_title/lifecycle.rs"]
mod lifecycle;
#[path = "tab_title/link_hover.rs"]
mod link_hover;
#[path = "tab_title/ownership.rs"]
mod ownership;

struct Fixture {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    ctx: Rc<GpuContext>,
    frame: NSRect,
    window: Retained<NSWindow>,
    pane_one: Retained<TerminalView>,
    pane_two: Retained<TerminalView>,
    dir_one: PathBuf,
    dir_two: PathBuf,
    dir_three: PathBuf,
    name_one: String,
    name_two: String,
    name_three: String,
    traffic_geometry_stable: bool,
    traffic_geometry_report: String,
    append_motion: mt_shell::window_background::TabHeaderSnapshot,
    original_drawable_layer: usize,
    second_drawable_layer: usize,
    detached: Option<Retained<NSWindow>>,
    problems: Vec<String>,
}

fn expect(problems: &mut Vec<String>, what: &str, ok: bool, detail: String) {
    println!("{} {what}: {detail}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        problems.push(format!("{what}: {detail}"));
    }
}

fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

fn pump_until(limit: f64, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(limit);
    while std::time::Instant::now() < deadline {
        if done() {
            return;
        }
        pump(0.05);
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mt-tab-title-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn make_window(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
        mtm,
        NSRect::new(NSPoint::new(-9000.0, -9000.0), NSSize::new(900.0, 600.0)),
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView,
    ));
    window.setFrameOrigin(NSPoint::new(-9000.0, -9000.0));
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn make_production_style_window(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSWindow> {
    let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
        mtm,
        frame,
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView,
    ));
    window.setFrameOrigin(frame.origin);
    window.setTitle(&NSString::from_str("Metalterm"));
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setTitlebarAppearsTransparent(true);
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn make_pane(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, frame: NSRect) -> Retained<TerminalView> {
    let renderer = Renderer::new(Rc::clone(ctx), 2.0).expect("no renderer");
    TerminalView::new(mtm, frame, renderer)
}

fn start_pane(pane: &TerminalView, cwd: &Path) {
    pane.start_clock_in(Some(cwd));
    pane.start_display_link();
}

fn send_command_digit(window: &NSWindow, digit: &str, key_code: u16) -> bool {
    let text = NSString::from_str(digit);
    let Some(event) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        NSEventModifierFlags::Command,
        0.0,
        window.windowNumber(),
        None,
        &text,
        &text,
        false,
        key_code,
    ) else {
        return false;
    };
    window.performKeyEquivalent(&event)
}

fn mouse_event(
    window: &NSWindow,
    event_type: NSEventType,
    location: NSPoint,
    event_number: isize,
) -> Retained<NSEvent> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        event_type,
        location,
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        event_number,
        1,
        1.0,
    )
    .expect("mouse event")
}

fn send_mouse(view: &objc2_app_kit::NSView, event_type: NSEventType, event: &NSEvent) {
    unsafe {
        match event_type {
            NSEventType::LeftMouseDown => {
                let _: () = objc2::msg_send![view, mouseDown: event];
            }
            NSEventType::LeftMouseDragged => {
                let _: () = objc2::msg_send![view, mouseDragged: event];
            }
            NSEventType::LeftMouseUp => {
                let _: () = objc2::msg_send![view, mouseUp: event];
            }
            _ => panic!("unsupported mouse event {event_type:?}"),
        }
    }
}

fn insert_text(pane: &TerminalView, text: &str) {
    let text = NSString::from_str(text);
    let replacement = NSRange::new(NSNotFound as usize, 0);
    unsafe {
        let _: () = objc2::msg_send![pane, insertText: &*text, replacementRange: replacement];
    }
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn traffic_lights_frontmost(window: &NSWindow) -> bool {
    let Some(frame_view) = window
        .contentView()
        .and_then(|content| unsafe { content.superview() })
    else {
        return false;
    };
    let Some(mut branch) = window
        .standardWindowButton(NSWindowButton::CloseButton)
        .and_then(|button| unsafe { button.superview() })
    else {
        return false;
    };
    loop {
        let Some(parent) = (unsafe { branch.superview() }) else {
            return false;
        };
        if std::ptr::eq(&*parent, &*frame_view) {
            break;
        }
        branch = parent;
    }
    frame_view
        .subviews()
        .iter()
        .last()
        .is_some_and(|front| std::ptr::eq(&*front, &*branch))
}

fn traffic_light_frames(window: &NSWindow) -> Vec<[f64; 4]> {
    [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ]
    .into_iter()
    .filter_map(|kind| window.standardWindowButton(kind))
    .map(|button| {
        let frame = button.frame();
        [
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
        ]
    })
    .collect()
}

#[derive(Debug, Clone)]
struct TrafficLightGeometry {
    stage: String,
    visible: bool,
    app_active: bool,
    key_window: bool,
    window_frame: [f64; 4],
    button_local: Vec<[f64; 4]>,
    button_window: Vec<[f64; 4]>,
    button_screen: Vec<[f64; 4]>,
    ancestor_local_and_window: Vec<(usize, [f64; 4], [f64; 4])>,
}

fn rect_points(rect: NSRect) -> [f64; 4] {
    [
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    ]
}

fn traffic_light_geometry(
    app: &NSApplication,
    window: &NSWindow,
    stage: impl Into<String>,
) -> TrafficLightGeometry {
    let mut button_local = Vec::with_capacity(3);
    let mut button_window = Vec::with_capacity(3);
    let mut button_screen = Vec::with_capacity(3);
    for kind in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        let Some(button) = window.standardWindowButton(kind) else {
            continue;
        };
        let in_window = button.convertRect_toView(button.bounds(), None);
        button_local.push(rect_points(button.frame()));
        button_window.push(rect_points(in_window));
        button_screen.push(rect_points(window.convertRectToScreen(in_window)));
    }

    let mut ancestor_local_and_window = Vec::new();
    let mut ancestor = window
        .standardWindowButton(NSWindowButton::CloseButton)
        .and_then(|button| unsafe { button.superview() });
    while let Some(view) = ancestor {
        ancestor_local_and_window.push((
            Retained::as_ptr(&view) as usize,
            rect_points(view.frame()),
            rect_points(view.convertRect_toView(view.bounds(), None)),
        ));
        ancestor = unsafe { view.superview() };
    }

    TrafficLightGeometry {
        stage: stage.into(),
        visible: window.isVisible(),
        app_active: app.isActive(),
        key_window: window.isKeyWindow(),
        window_frame: rect_points(window.frame()),
        button_local,
        button_window,
        button_screen,
        ancestor_local_and_window,
    }
}

fn traffic_lights_relative_to_window_top(sample: &TrafficLightGeometry) -> Vec<[f64; 4]> {
    sample
        .button_window
        .iter()
        .map(|frame| {
            [
                frame[0],
                sample.window_frame[3] - frame[1] - frame[3],
                frame[2],
                frame[3],
            ]
        })
        .collect()
}

fn same_window_button_geometry(left: &TrafficLightGeometry, right: &TrafficLightGeometry) -> bool {
    let left = traffic_lights_relative_to_window_top(left);
    let right = traffic_lights_relative_to_window_top(right);
    left.len() == 3
        && right.len() == 3
        && left.iter().zip(&right).all(|(left, right)| {
            left.iter()
                .zip(right)
                .all(|(left, right)| (left - right).abs() <= 1e-6)
        })
}

fn traffic_light_geometry_is_complete(sample: &TrafficLightGeometry) -> bool {
    !sample.stage.is_empty()
        && sample.window_frame.iter().all(|value| value.is_finite())
        && sample.button_local.len() == 3
        && sample.button_window.len() == 3
        && sample.button_screen.len() == 3
        && !sample.ancestor_local_and_window.is_empty()
        && sample
            .button_local
            .iter()
            .chain(&sample.button_window)
            .chain(&sample.button_screen)
            .flatten()
            .all(|value| value.is_finite())
        && sample
            .ancestor_local_and_window
            .iter()
            .all(|(_, local, window)| local.iter().chain(window).all(|value| value.is_finite()))
}

fn traffic_light_geometry_detail(
    stable: bool,
    local_before: &[[f64; 4]],
    local_after: &[[f64; 4]],
    samples: &[TrafficLightGeometry],
) -> String {
    if stable {
        return format!(
            "samples={}, reference_left_top={:?}, last_left_top={:?}",
            samples.len(),
            samples.first().map(traffic_lights_relative_to_window_top),
            samples.last().map(traffic_lights_relative_to_window_top),
        );
    }
    format!("local_before={local_before:?}, local_after={local_after:?}, trace={samples:#?}")
}

fn drain_appkit_events_for_geometry(
    app: &NSApplication,
    window: &NSWindow,
    cycle: usize,
    samples: &mut Vec<TrafficLightGeometry>,
) {
    for event_index in 0..32 {
        let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&NSDate::distantPast()),
            unsafe { NSDefaultRunLoopMode },
            true,
        ) else {
            break;
        };
        samples.push(traffic_light_geometry(
            app,
            window,
            format!("cycle-{cycle}-event-{event_index}-before-send"),
        ));
        app.sendEvent(&event);
        samples.push(traffic_light_geometry(
            app,
            window,
            format!("cycle-{cycle}-event-{event_index}-after-send"),
        ));
    }
    samples.push(traffic_light_geometry(
        app,
        window,
        format!("cycle-{cycle}-before-update-windows"),
    ));
    app.updateWindows();
    samples.push(traffic_light_geometry(
        app,
        window,
        format!("cycle-{cycle}-after-update-windows"),
    ));
}

#[derive(Debug, Clone, PartialEq)]
struct HeaderGeometry {
    outer: NSRect,
    header: NSRect,
    band_height_milli: i64,
    pane: NSRect,
    chrome_top_pixels: f64,
    header_controls_visible: bool,
    settings: NSRect,
    lights: Vec<[f64; 4]>,
}

fn header_geometry(window: &NSWindow, pane: &TerminalView) -> HeaderGeometry {
    let header =
        mt_shell::window_background::tab_header_view_for_probe(window).expect("installed header");
    let content = window.contentView().expect("window content");
    let settings = header
        .subviews()
        .iter()
        .find_map(|view| {
            let button = view.downcast_ref::<objc2_app_kit::NSButton>()?;
            (button.tag() == -2 && !button.isHidden())
                .then(|| button.convertRect_toView(button.bounds(), None))
        })
        .expect("visible Settings hit target");
    let app = NSApplication::sharedApplication(window.mtm());
    HeaderGeometry {
        outer: window.frame(),
        header: header.frame(),
        band_height_milli: mt_shell::window_background::tab_header_snapshot(window)
            .band_height_milli,
        pane: pane.convertRect_toView(pane.bounds(), Some(&content)),
        chrome_top_pixels: pane.resize_snapshot().chrome_top_pixels,
        header_controls_visible: pane.resize_snapshot().header_controls_visible,
        settings,
        lights: traffic_lights_relative_to_window_top(&traffic_light_geometry(
            &app,
            window,
            "header-transition",
        )),
    }
}

fn header_partition_matches(
    window: &NSWindow,
    geometry: &HeaderGeometry,
    expanded: bool,
    zoom: f64,
) -> bool {
    let scale = window.backingScaleFactor().max(1.0);
    let bounds = window.contentView().expect("content").bounds();
    let expected_header = ((if expanded { 45.0 } else { 33.6 }) * zoom * scale).round() / scale;
    let layout = window.contentLayoutRect();
    let system_top_inset =
        (bounds.origin.y + bounds.size.height - layout.origin.y - layout.size.height).max(0.0);
    let expected_pixels = expected_header.max(system_top_inset) * scale;
    (geometry.header.size.height - expected_header).abs() < 1e-6
        && (geometry.band_height_milli as f64 / 1000.0 - expected_header).abs() < 1e-6
        && geometry.header.origin.x == bounds.origin.x
        && geometry.header.size.width == bounds.size.width
        && geometry.pane.origin == bounds.origin
        && geometry.pane.size.width == bounds.size.width
        && geometry.pane.size.height == bounds.size.height
        && (geometry.chrome_top_pixels - expected_pixels).abs() < 1e-6
        && !geometry.header_controls_visible
        && (geometry.header.origin.y + geometry.header.size.height
            - bounds.origin.y
            - bounds.size.height)
            .abs()
            < 1e-6
}

fn fixed_header_controls(before: &HeaderGeometry, after: &HeaderGeometry) -> bool {
    before.outer == after.outer
        && before.settings == after.settings
        && before.lights == after.lights
}

fn collect_panes(view: &objc2_app_kit::NSView, out: &mut Vec<Retained<TerminalView>>) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        out.push(pane.retain());
        return;
    }
    for child in view.subviews() {
        collect_panes(&child, out);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("tab_title: test");
        }
        return;
    }

    mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
    let mut settings = mt_core::settings::Settings::default();
    settings.set(
        mt_core::Field::WindowConfirmClose,
        &mt_core::Value::Text(String::from("never")),
    );
    mt_gpu::settings_store::replace_for_tests(settings);
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    let traffic_geometry_onscreen =
        std::env::var_os("MT_TAB_TITLE_TRAFFIC_GEOMETRY_ONSCREEN").is_some();
    let traffic_geometry_activate =
        std::env::var_os("MT_TAB_TITLE_TRAFFIC_GEOMETRY_ACTIVATE").is_some();
    let traffic_geometry_resize =
        std::env::var_os("MT_TAB_TITLE_TRAFFIC_GEOMETRY_RESIZE").is_some();
    let traffic_geometry_only =
        traffic_geometry_onscreen || traffic_geometry_activate || traffic_geometry_resize;
    if traffic_geometry_activate {
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        app.finishLaunching();
    } else {
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    }
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let dir_one = scratch("one");
    let dir_two = scratch("two");
    let dir_three = scratch("three");
    let name_one = dir_one.file_name().unwrap().to_string_lossy().into_owned();
    let name_two = dir_two.file_name().unwrap().to_string_lossy().into_owned();
    let name_three = dir_three
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let initial_frame = if traffic_geometry_only && !traffic_geometry_resize {
        NSRect::new(NSPoint::ZERO, NSSize::new(640.0, 360.0))
    } else {
        NSRect::new(NSPoint::new(-9000.0, -9000.0), NSSize::new(900.0, 600.0))
    };
    let window = make_production_style_window(mtm, initial_frame);
    let initial_offscreen_origin = window.frame().origin;
    let mut traffic_geometry = vec![traffic_light_geometry(&app, &window, "allocated")];
    window.setTitle(&NSString::from_str(&name_one));
    let frame = NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size);
    let pane_one = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&window, &pane_one, mtm);
    traffic_geometry.push(traffic_light_geometry(&app, &window, "content-installed"));
    window.makeFirstResponder(Some(&pane_one));
    if traffic_geometry_resize {
        window.setContentSize(NSSize::new(640.0, 360.0));
        traffic_geometry.push(traffic_light_geometry(
            &app,
            &window,
            "content-resized-hidden",
        ));
        app.updateWindows();
        traffic_geometry.push(traffic_light_geometry(
            &app,
            &window,
            "content-resized-update-windows",
        ));
    }
    window.center();
    traffic_geometry.push(traffic_light_geometry(&app, &window, "centered-hidden"));
    if !traffic_geometry_only {
        window.setFrameOrigin(initial_offscreen_origin);
    }
    traffic_geometry.push(traffic_light_geometry(
        &app,
        &window,
        "ready-to-order-hidden",
    ));
    let traffic_before_order = traffic_light_frames(&window);
    let hidden_until_final_geometry = !window.isVisible();
    window.makeKeyAndOrderFront(None);
    traffic_geometry.push(traffic_light_geometry(&app, &window, "ordered-immediate"));
    if traffic_geometry_activate {
        app.activate();
        traffic_geometry.push(traffic_light_geometry(&app, &window, "activated-immediate"));
    }
    start_pane(&pane_one, &dir_one);
    for update in 0..24 {
        if traffic_geometry_only {
            drain_appkit_events_for_geometry(&app, &window, update, &mut traffic_geometry);
        }
        pump(1.0 / 240.0);
        traffic_geometry.push(traffic_light_geometry(
            &app,
            &window,
            format!("ordered-update-{update}"),
        ));
    }
    if traffic_geometry_resize {
        window.setContentSize(NSSize::new(700.0, 400.0));
        traffic_geometry.push(traffic_light_geometry(
            &app,
            &window,
            "content-resized-visible",
        ));
        app.updateWindows();
        traffic_geometry.push(traffic_light_geometry(
            &app,
            &window,
            "content-resized-visible-update-windows",
        ));
        drain_appkit_events_for_geometry(&app, &window, 24, &mut traffic_geometry);
        pump(1.0 / 240.0);
        traffic_geometry.push(traffic_light_geometry(
            &app,
            &window,
            "content-resized-visible-update",
        ));
    }
    let traffic_after_order = traffic_light_frames(&window);
    let ordered_sample = traffic_geometry
        .iter()
        .position(|sample| sample.stage == "ordered-immediate")
        .expect("ordered traffic-light sample");
    let traffic_geometry_stable = hidden_until_final_geometry
        && traffic_geometry[..ordered_sample]
            .iter()
            .all(|sample| !sample.visible)
        && traffic_geometry[ordered_sample..]
            .iter()
            .all(|sample| sample.visible)
        && traffic_geometry
            .iter()
            .all(traffic_light_geometry_is_complete)
        && (!traffic_geometry_activate
            || traffic_geometry
                .iter()
                .any(|sample| sample.app_active && sample.key_window))
        && traffic_geometry
            .iter()
            .all(|sample| same_window_button_geometry(&traffic_geometry[0], sample));
    let traffic_geometry_report = traffic_light_geometry_detail(
        traffic_geometry_stable,
        &traffic_before_order,
        &traffic_after_order,
        &traffic_geometry,
    );
    if traffic_geometry_only {
        println!(
            "{} sampled startup window-space traffic-light geometry: {traffic_geometry_report}",
            if traffic_geometry_stable {
                "ok  "
            } else {
                "FAIL"
            },
        );
        window.close();
        app.updateWindows();
        pump(0.05);
        let _ = std::fs::remove_dir_all(&dir_one);
        let _ = std::fs::remove_dir_all(&dir_two);
        let _ = std::fs::remove_dir_all(&dir_three);
        if !traffic_geometry_stable {
            std::process::exit(1);
        }
        return;
    }
    let original_drawable_layer = pane_one.drawable_layer_identity_for_test();

    let pane_two = make_pane(mtm, &ctx, frame);
    let second_drawable_layer = pane_two.drawable_layer_identity_for_test();
    assert!(mt_shell::window_background::append_tab(
        &window, &pane_two, mtm, &name_two,
    ));
    let append_motion = mt_shell::window_background::tab_header_snapshot(&window);
    window.makeFirstResponder(Some(&pane_two));
    start_pane(&pane_two, &dir_two);
    pump_until(10.0, || {
        let header = mt_shell::window_background::tab_header_snapshot(&window);
        header.labels == [name_one.as_str(), name_two.as_str()]
    });

    let mut fixture = Fixture {
        mtm,
        app,
        ctx,
        frame,
        window,
        pane_one,
        pane_two,
        dir_one,
        dir_two,
        dir_three,
        name_one,
        name_two,
        name_three,
        traffic_geometry_stable,
        traffic_geometry_report,
        append_motion,
        original_drawable_layer,
        second_drawable_layer,
        detached: None,
        problems: Vec::new(),
    };
    lifecycle::run(&mut fixture);
    ownership::run(&mut fixture);
    drag_and_overflow::run(&mut fixture);
}
