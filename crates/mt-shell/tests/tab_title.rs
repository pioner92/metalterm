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
    let expected = ((if expanded { 45.0 } else { 33.6 }) * zoom * scale).round() / scale;
    let bounds = window.contentView().expect("content").bounds();
    (geometry.header.size.height - expected).abs() < 1e-6
        && (geometry.band_height_milli as f64 / 1000.0 - expected).abs() < 1e-6
        && geometry.header.origin.x == bounds.origin.x
        && geometry.header.size.width == bounds.size.width
        && geometry.pane.origin == bounds.origin
        && geometry.pane.size.width == bounds.size.width
        && (geometry.pane.origin.y + geometry.pane.size.height - geometry.header.origin.y).abs()
            < 1e-6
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

    let mut problems = Vec::new();
    let mut expect = |what: &str, ok: bool, detail: String| {
        println!("{} {what}: {detail}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            problems.push(format!("{what}: {detail}"));
        }
    };

    expect(
        "sampled startup and resize points preserve native traffic-light geometry",
        traffic_geometry_stable,
        traffic_geometry_report,
    );

    let header = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "adding a tab animates its appearance while the pinned action group stays fixed",
        append_motion.motion_active
            && append_motion.appearing_tabs == 2
            && !append_motion.plus_moving,
        format!("motion={append_motion:?}"),
    );
    expect(
        "two custom tabs live under one stable NSWindow",
        mt_shell::window_background::tab_count(&window) == 2
            && window.tabGroup().is_none()
            && !header.native_bar_visible
            && header.count == 2
            && header.labels == [name_one.as_str(), name_two.as_str()]
            && header.selected == Some(1),
        format!(
            "window={}, count={}, native_group={}, header={header:?}",
            window.windowNumber(),
            mt_shell::window_background::tab_count(&window),
            window.tabGroup().is_some(),
        ),
    );
    expect(
        "each appended tab keeps its own stable CAMetalLayer while hidden or selected",
        pane_two.drawable_layer_identity_for_test() == second_drawable_layer
            && pane_one.drawable_layer_identity_for_test() == original_drawable_layer
            && pane_one.drawable_layer_identity_for_test()
                != pane_two.drawable_layer_identity_for_test(),
        format!(
            "first_original={original_drawable_layer:#x}, second_original={second_drawable_layer:#x}, selected={:#x}, hidden={:#x}",
            pane_two.drawable_layer_identity_for_test(),
            pane_one.drawable_layer_identity_for_test(),
        ),
    );
    expect(
        "traffic lights remain above the custom content tree",
        traffic_lights_frontmost(&window),
        format!("frontmost={}", traffic_lights_frontmost(&window)),
    );
    expect(
        "the custom header never gives a tab press to AppKit's automatic window drag",
        !header.automatic_window_drag,
        format!("automatic_window_drag={}", header.automatic_window_drag),
    );

    // Let the append animation finish so its timer cannot be mistaken for the repaint caused
    // by the theme broadcast. No tab/window action is sent between these two snapshots.
    pump_until(2.0, || {
        !mt_shell::window_background::tab_header_snapshot(&window).motion_active
    });
    let theme_before = mt_shell::window_background::tab_header_snapshot(&window);
    let original_theme = theme_before.theme_key.expect("installed header theme");
    let alternate_theme = if original_theme == "palenight" {
        "metalterm"
    } else {
        "palenight"
    };
    let alternate_palette =
        mt_gpu::settings_store::theme_by_key(alternate_theme).expect("built-in probe theme");
    mt_shell::settings_ui::write_theme_for_probe(alternate_theme);
    let theme_immediate = mt_shell::window_background::tab_header_snapshot(&window);
    let pane_theme_immediate = pane_two
        .pane_chrome()
        .map(|chrome| chrome.theme.key)
        .unwrap_or("<borrowed>");
    let stored_theme_immediate = mt_gpu::settings_store::shared()
        .borrow()
        .get(mt_core::Field::Theme)
        .as_text()
        .unwrap_or("<invalid>")
        .to_owned();
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).draw_calls
            > theme_before.draw_calls
    });
    let theme_painted = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "a live theme change synchronously rethemes and schedules the custom header without interaction",
        theme_immediate.theme_key == Some(alternate_theme)
            && theme_immediate.palette_bg == Some(alternate_palette.bg)
            && theme_immediate.palette_fg == Some(alternate_palette.fg)
            && theme_immediate.palette_accent == Some(alternate_palette.accent)
            && theme_immediate.title_measurements == theme_before.title_measurements
            && theme_immediate.title_run_builds == theme_before.title_run_builds
            && theme_painted.theme_key == Some(alternate_theme)
            && theme_painted.draw_calls > theme_before.draw_calls,
        format!(
            "stored={stored_theme_immediate:?}, pane={pane_theme_immediate:?}, before={theme_before:?}, immediate={theme_immediate:?}, painted={theme_painted:?}"
        ),
    );

    // A settings broadcast used to regrid every renderer but skip the window-owned header's
    // layout pass. Its tab/button frames changed only after the next hover or tab action.
    let original_scale = mt_gpu::settings_store::shared()
        .borrow()
        .get(mt_core::Field::UiZoom)
        .as_float()
        .unwrap_or(1.0);
    let alternate_scale = if original_scale < 1.3 { 1.3 } else { 0.9 };
    let scale_before = mt_shell::window_background::tab_header_snapshot(&window);
    mt_shell::settings_ui::write_ui_scale_for_probe(alternate_scale);
    let scale_immediate = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "UI scale synchronously relayouts tabs and pinned controls without pointer interaction",
        scale_immediate.band_height_milli != scale_before.band_height_milli
            && scale_immediate.tab_height_milli != scale_before.tab_height_milli
            && scale_immediate.tab_widths_milli != scale_before.tab_widths_milli
            && scale_immediate.plus_rect_milli.2 == scale_immediate.tab_height_milli
            && scale_immediate.plus_rect_milli.3 == scale_immediate.tab_height_milli
            && scale_immediate.plus_rect_milli.1
                == scale_immediate
                    .band_height_milli
                    .saturating_sub(scale_immediate.tab_height_milli),
        format!("before={scale_before:?}, immediate={scale_immediate:?}"),
    );
    mt_shell::settings_ui::write_ui_scale_for_probe(original_scale);

    // Reloading an edited selected custom theme keeps both its key and background. The
    // complete Theme must still cross the compact surface cache so foreground/accent
    // changes reach the real AppKit palette. Re-broadcasting the unchanged result must be
    // a no-op for the header.
    const CUSTOM_THEME_KEY: &str = "custom:live-header-probe";
    let custom_first = mt_core::Theme {
        key: CUSTOM_THEME_KEY,
        name: "Live header probe",
        note: "first palette",
        fg: 0x1234_56ff,
        accent: 0x6543_21ff,
        ..alternate_palette
    };
    let custom_second = mt_core::Theme {
        note: "edited palette",
        fg: 0xa1b2_c3ff,
        accent: 0x0f1e_2dff,
        ..custom_first
    };
    let custom_record = |theme: mt_core::Theme| mt_core::CustomTheme {
        key: CUSTOM_THEME_KEY.to_owned(),
        name: "Live header probe".to_owned(),
        note: theme.note.to_owned(),
        theme,
        ansi: theme.ansi(),
        source: PathBuf::from("live-header-probe.theme"),
        format: mt_core::ThemeFormat::Ghostty,
    };
    mt_gpu::settings_store::replace_custom_themes_for_probe(vec![custom_record(custom_first)]);
    mt_shell::settings_ui::write_theme_for_probe(CUSTOM_THEME_KEY);
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).palette_fg
            == Some(custom_first.fg)
    });
    let custom_first_painted = mt_shell::window_background::tab_header_snapshot(&window);
    mt_gpu::settings_store::replace_custom_themes_for_probe(vec![custom_record(custom_second)]);
    mt_shell::settings_ui::broadcast_theme_reload_for_probe();
    let custom_reload_immediate = mt_shell::window_background::tab_header_snapshot(&window);
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).draw_calls
            > custom_first_painted.draw_calls
    });
    let custom_reload_painted = mt_shell::window_background::tab_header_snapshot(&window);
    mt_shell::settings_ui::broadcast_theme_reload_for_probe();
    let unchanged_reload = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "same-key same-background custom theme reload updates actual header colours once",
        custom_first.bg == custom_second.bg
            && custom_reload_immediate.theme_key == Some(CUSTOM_THEME_KEY)
            && custom_reload_immediate.palette_bg == Some(custom_second.bg)
            && custom_reload_immediate.palette_fg == Some(custom_second.fg)
            && custom_reload_immediate.palette_accent == Some(custom_second.accent)
            && custom_reload_immediate.title_measurements
                == custom_first_painted.title_measurements
            && custom_reload_immediate.title_run_builds == custom_first_painted.title_run_builds
            && custom_reload_painted.draw_calls > custom_first_painted.draw_calls
            && unchanged_reload.palette_fg == Some(custom_second.fg)
            && unchanged_reload.draw_calls == custom_reload_painted.draw_calls,
        format!(
            "first={custom_first_painted:?}, immediate={custom_reload_immediate:?}, painted={custom_reload_painted:?}, unchanged={unchanged_reload:?}"
        ),
    );
    mt_shell::settings_ui::write_theme_for_probe(original_theme);
    mt_gpu::settings_store::replace_custom_themes_for_probe(Vec::new());
    pump_until(2.0, || {
        mt_shell::window_background::tab_header_snapshot(&window).theme_key == Some(original_theme)
    });
    let two_tab_ax = mt_shell::window_background::accessibility_tab_controls_for_probe(&window);
    expect(
        "AX hides the overflow control when two tabs fit without leaving a dead target",
        two_tab_ax
            == [
                (0, false, true),
                (1, false, true),
                (-1, false, true),
                (-3, true, true),
                (-2, false, true),
            ],
        format!("controls={two_tab_ax:?}"),
    );

    // Approach the exact two-tab overflow threshold first so the assertions exercise
    // only the action-group transition, not a large synthetic window jump.
    window.setContentSize(NSSize::new(450.0, 600.0));
    window
        .contentView()
        .expect("window content")
        .layoutSubtreeIfNeeded();
    pump(0.25);
    window.setContentSize(NSSize::new(420.0, 600.0));
    window
        .contentView()
        .expect("window content")
        .layoutSubtreeIfNeeded();
    let chevron_appearing = mt_shell::window_background::tab_header_snapshot(&window);
    pump(0.15);
    let (_, _, appearing_plus, appearing_overview) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&window);
    let appearing_ax = mt_shell::window_background::accessibility_tab_frames_for_probe(&window);
    pump(0.1);
    let chevron_visible = mt_shell::window_background::tab_header_snapshot(&window);
    window.setContentSize(NSSize::new(450.0, 600.0));
    window
        .contentView()
        .expect("window content")
        .layoutSubtreeIfNeeded();
    let chevron_disappearing = mt_shell::window_background::tab_header_snapshot(&window);
    pump(0.1);
    let (_, _, disappearing_plus, disappearing_overview) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&window);
    let disappearing_ax = mt_shell::window_background::accessibility_tab_frames_for_probe(&window);
    pump(0.15);
    let chevron_hidden = mt_shell::window_background::tab_header_snapshot(&window);
    let (_, _, _, hidden_overview) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&window);
    window.setContentSize(NSSize::new(900.0, 600.0));
    let controls_do_not_overlap = appearing_plus.0 + appearing_plus.2 <= appearing_overview.0
        && disappearing_plus.0 + disappearing_plus.2 <= disappearing_overview.0;
    let overview_ax_tracks = appearing_ax
        .iter()
        .find(|(tag, hidden, _)| *tag == -3 && !*hidden)
        .is_some_and(|(_, _, frame)| *frame == appearing_overview)
        && disappearing_ax
            .iter()
            .find(|(tag, hidden, _)| *tag == -3 && !*hidden)
            .is_some_and(|(_, _, frame)| *frame == disappearing_overview);
    expect(
        "overflow chevron appearance and removal slide the plus with header layout motion",
        chevron_appearing.overflow
            && chevron_appearing.overview_rect_milli.2 == 34_000
            && chevron_appearing.motion_active
            && chevron_appearing.plus_moving
            && chevron_visible.overflow
            && !chevron_visible.motion_active
            && !chevron_disappearing.overflow
            && chevron_disappearing.overview_rect_milli.2 == 0
            && chevron_disappearing.motion_active
            && chevron_disappearing.plus_moving
            && !chevron_hidden.overflow
            && !chevron_hidden.motion_active
            && hidden_overview.2 == 0
            && controls_do_not_overlap
            && overview_ax_tracks,
        format!(
            "appearing={chevron_appearing:?}/{appearing_plus:?}/{appearing_overview:?}/{appearing_ax:?}, visible={chevron_visible:?}, disappearing={chevron_disappearing:?}/{disappearing_plus:?}/{disappearing_overview:?}/{disappearing_ax:?}, hidden={chevron_hidden:?}"
        ),
    );

    // Sparse-fit close used to rebuild the final strip before animating the survivor,
    // so the old trailing tab was culled for the first part of the transition. The plus,
    // paint clip, pointer geometry and AX frames must share one presentation boundary.
    let sparse_close_window = make_window(mtm);
    sparse_close_window.setContentSize(NSSize::new(900.0, 600.0));
    let sparse_frame = NSRect::new(NSPoint::ZERO, sparse_close_window.contentLayoutRect().size);
    let sparse_a = make_pane(mtm, &ctx, sparse_frame);
    let sparse_b = make_pane(mtm, &ctx, sparse_frame);
    let sparse_c = make_pane(mtm, &ctx, sparse_frame);
    mt_shell::window_background::install(&sparse_close_window, &sparse_a, mtm);
    sparse_close_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &sparse_close_window,
        &sparse_b,
        mtm,
        "sparse-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &sparse_close_window,
        &sparse_c,
        mtm,
        "sparse-c",
    ));
    pump(0.25);
    assert!(mt_shell::window_background::close_tab_for_probe(
        &sparse_close_window,
        1,
    ));
    let sparse_motion = mt_shell::window_background::tab_header_snapshot(&sparse_close_window);
    let (sparse_tabs, sparse_strip, sparse_plus, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&sparse_close_window);
    let sparse_ax =
        mt_shell::window_background::accessibility_tab_frames_for_probe(&sparse_close_window);
    let last_tab_inside_clip = sparse_tabs
        .last()
        .is_some_and(|rect| rect.0 + rect.2 <= sparse_strip.0 + sparse_strip.2);
    let survivor_ax_matches = sparse_ax
        .iter()
        .find(|(tag, hidden, _)| *tag == 1 && !*hidden)
        .is_some_and(|(_, _, frame)| sparse_tabs.get(1) == Some(frame));
    let plus_ax_matches = sparse_ax
        .iter()
        .find(|(tag, hidden, _)| *tag == -1 && !*hidden)
        .is_some_and(|(_, _, frame)| *frame == sparse_plus);
    expect(
        "sparse close keeps survivors, plus, pointer clip and AX on one animated layout",
        sparse_motion.motion_active
            && sparse_motion.moving_tabs > 0
            && sparse_motion.plus_moving
            && last_tab_inside_clip
            && survivor_ax_matches
            && plus_ax_matches,
        format!(
            "motion={sparse_motion:?}, tabs={sparse_tabs:?}, strip={sparse_strip:?}, plus={sparse_plus:?}, ax={sparse_ax:?}",
        ),
    );
    // A direct resize or UI-scale relayout cancels tab structure slides. Presentation
    // and native Accessibility frames must be republished in the same callback.
    sparse_close_window.setContentSize(NSSize::new(880.0, 600.0));
    sparse_close_window
        .contentView()
        .expect("sparse close content")
        .layoutSubtreeIfNeeded();
    let (resized_sparse_tabs, _, _, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&sparse_close_window);
    let resized_sparse_ax =
        mt_shell::window_background::accessibility_tab_frames_for_probe(&sparse_close_window);
    let resized_ax_matches = resized_sparse_tabs.iter().enumerate().all(|(index, rect)| {
        resized_sparse_ax
            .iter()
            .find(|(tag, hidden, _)| *tag == index as isize && !*hidden)
            .is_some_and(|(_, _, frame)| frame == rect)
    });
    expect(
        "cancelling structure motion republishes final Accessibility frames immediately",
        resized_ax_matches,
        format!("tabs={resized_sparse_tabs:?}, ax={resized_sparse_ax:?}"),
    );
    pump(0.25);
    sparse_close_window.close();

    // Width is presentation geometry too. Expanding survivors at their old x positions
    // used to overlap neighbours and let a visible tab click close the tab underneath.
    let adaptive_close_window = make_window(mtm);
    adaptive_close_window.setContentSize(NSSize::new(800.0, 600.0));
    let adaptive_frame = NSRect::new(
        NSPoint::ZERO,
        adaptive_close_window.contentLayoutRect().size,
    );
    let adaptive_a = make_pane(mtm, &ctx, adaptive_frame);
    mt_shell::window_background::install(&adaptive_close_window, &adaptive_a, mtm);
    adaptive_close_window.makeKeyAndOrderFront(None);
    for title in ["adaptive-b", "adaptive-c", "adaptive-d"] {
        let pane = make_pane(mtm, &ctx, adaptive_frame);
        assert!(mt_shell::window_background::append_tab(
            &adaptive_close_window,
            &pane,
            mtm,
            title,
        ));
    }
    pump(0.25);
    assert!(mt_shell::window_background::close_tab_for_probe(
        &adaptive_close_window,
        3,
    ));
    let adaptive_motion = mt_shell::window_background::tab_header_snapshot(&adaptive_close_window);
    let (adaptive_tabs, _, _, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&adaptive_close_window);
    let adaptive_ax =
        mt_shell::window_background::accessibility_tab_frames_for_probe(&adaptive_close_window);
    let adaptive_nonoverlap = adaptive_tabs
        .windows(2)
        .all(|pair| pair[0].0 + pair[0].2 <= pair[1].0);
    let adaptive_ax_matches = adaptive_tabs.iter().enumerate().all(|(index, rect)| {
        adaptive_ax
            .iter()
            .find(|(tag, hidden, _)| *tag == index as isize && !*hidden)
            .is_some_and(|(_, _, frame)| frame == rect)
    });
    expect(
        "adaptive survivor widths animate without visual or hit-target overlap",
        adaptive_motion.motion_active && adaptive_nonoverlap && adaptive_ax_matches,
        format!("motion={adaptive_motion:?}, tabs={adaptive_tabs:?}, ax={adaptive_ax:?}"),
    );
    pump(0.25);
    adaptive_close_window.close();

    let pointer_close_window = make_window(mtm);
    pointer_close_window.setContentSize(NSSize::new(450.0, 600.0));
    let pointer_frame = NSRect::new(NSPoint::ZERO, pointer_close_window.contentLayoutRect().size);
    let pointer_a = make_pane(mtm, &ctx, pointer_frame);
    mt_shell::window_background::install(&pointer_close_window, &pointer_a, mtm);
    pointer_close_window.makeKeyAndOrderFront(None);
    for title in ["pointer-b", "pointer-c", "pointer-d"] {
        let pane = make_pane(mtm, &ctx, pointer_frame);
        assert!(mt_shell::window_background::append_tab(
            &pointer_close_window,
            &pane,
            mtm,
            title,
        ));
    }
    pump(0.25);
    assert!(mt_shell::window_background::tab_header_snapshot(&pointer_close_window).overflow);
    assert!(
        mt_shell::window_background::begin_pointer_close_series_for_probe(&pointer_close_window,)
    );
    assert!(mt_shell::window_background::close_tab_for_probe(
        &pointer_close_window,
        0,
    ));
    assert!(mt_shell::window_background::close_tab_for_probe(
        &pointer_close_window,
        0,
    ));
    let frozen_pointer_close =
        mt_shell::window_background::tab_header_snapshot(&pointer_close_window);
    assert!(
        mt_shell::window_background::finish_pointer_close_series_for_probe(&pointer_close_window,)
    );
    let released_pointer_close =
        mt_shell::window_background::tab_header_snapshot(&pointer_close_window);
    expect(
        "ending a rapid pointer-close series preserves the new overflow control animation",
        frozen_pointer_close.overflow
            && !released_pointer_close.overflow
            && released_pointer_close.motion_active
            && released_pointer_close.plus_moving,
        format!("frozen={frozen_pointer_close:?}, released={released_pointer_close:?}",),
    );
    pump(0.25);
    pointer_close_window.close();

    let repeat_close_window = make_window(mtm);
    repeat_close_window.setContentSize(NSSize::new(900.0, 600.0));
    let repeat_frame = NSRect::new(NSPoint::ZERO, repeat_close_window.contentLayoutRect().size);
    let repeat_a = make_pane(mtm, &ctx, repeat_frame);
    mt_shell::window_background::install(&repeat_close_window, &repeat_a, mtm);
    repeat_close_window.makeKeyAndOrderFront(None);
    for title in ["repeat-b", "repeat-c"] {
        let pane = make_pane(mtm, &ctx, repeat_frame);
        assert!(mt_shell::window_background::append_tab(
            &repeat_close_window,
            &pane,
            mtm,
            title,
        ));
    }
    pump(0.25);
    assert!(
        mt_shell::window_background::begin_pointer_close_series_for_probe(&repeat_close_window,)
    );
    assert!(mt_shell::window_background::close_tab_for_probe(
        &repeat_close_window,
        2,
    ));
    let (_, _, repeat_moving_plus, _) =
        mt_shell::window_background::tab_presentation_geometry_for_probe(&repeat_close_window);
    let repeat_final_plus =
        mt_shell::window_background::tab_header_snapshot(&repeat_close_window).plus_rect_milli;
    let repeat_header =
        mt_shell::window_background::tab_header_view_for_probe(&repeat_close_window)
            .expect("repeat-close header");
    let repeat_plus_local = NSPoint::new(
        (repeat_moving_plus.0 + repeat_moving_plus.2 / 2) as f64 / 1000.0,
        (repeat_moving_plus.1 + repeat_moving_plus.3 / 2) as f64 / 1000.0,
    );
    assert!(repeat_plus_local.x * 1000.0 >= (repeat_final_plus.0 + repeat_final_plus.2) as f64);
    let repeat_plus_window = repeat_header.convertPoint_toView(repeat_plus_local, None);
    let repeat_count = mt_shell::window_background::tab_count(&repeat_close_window);
    let repeat_down = mouse_event(
        &repeat_close_window,
        NSEventType::LeftMouseDown,
        repeat_plus_window,
        9_980,
    );
    send_mouse(&repeat_header, NSEventType::LeftMouseDown, &repeat_down);
    let second_repeat_down = mouse_event(
        &repeat_close_window,
        NSEventType::LeftMouseDown,
        repeat_plus_window,
        9_981,
    );
    send_mouse(
        &repeat_header,
        NSEventType::LeftMouseDown,
        &second_repeat_down,
    );
    expect(
        "repeated close clicks cannot turn into New Tab under the moving plus",
        mt_shell::window_background::tab_count(&repeat_close_window) == repeat_count,
        format!(
            "moving_plus={repeat_moving_plus:?}, final_plus={repeat_final_plus:?}, count={repeat_count}->{}",
            mt_shell::window_background::tab_count(&repeat_close_window),
        ),
    );
    pump(0.25);
    repeat_close_window.close();

    let clean_window = make_window(mtm);
    clean_window.setTitle(&NSString::from_str("single-clean"));
    let clean_frame = NSRect::new(NSPoint::ZERO, clean_window.contentLayoutRect().size);
    let clean_pane = make_pane(mtm, &ctx, clean_frame);
    mt_shell::window_background::install(&clean_window, &clean_pane, mtm);
    let clean_before_order = header_geometry(&clean_window, &clean_pane);
    clean_window.makeKeyAndOrderFront(None);
    clean_window.makeFirstResponder(Some(&clean_pane));
    start_pane(&clean_pane, &dir_one);
    pump_until(5.0, || clean_pane.resize_snapshot().session_grid.is_some());
    let clean_bounds = clean_pane.bounds();
    let clean_compact = header_geometry(&clean_window, &clean_pane);
    let clean_default = mt_shell::window_background::tab_header_snapshot(&clean_window);
    let clean_default_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&clean_window);
    mt_shell::settings_ui::write_always_show_tabs_for_probe(true);
    let clean_always = mt_shell::window_background::tab_header_snapshot(&clean_window);
    let clean_expanded = header_geometry(&clean_window, &clean_pane);
    let expanded_grid = clean_pane.resize_snapshot();
    let clean_always_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&clean_window);
    mt_shell::settings_ui::write_always_show_tabs_for_probe(false);
    let clean_restored = mt_shell::window_background::tab_header_snapshot(&clean_window);
    let clean_returned = header_geometry(&clean_window, &clean_pane);
    let restored_grid = clean_pane.resize_snapshot();
    expect(
        "single-tab header height is final before order and settings changes preserve native controls and the PTY grid",
        clean_before_order.header == clean_compact.header
            && clean_before_order.pane == clean_compact.pane
            && clean_before_order.settings == clean_compact.settings
            && clean_before_order.lights == clean_compact.lights
            && header_partition_matches(&clean_window, &clean_compact, false, 1.0)
            && header_partition_matches(&clean_window, &clean_expanded, true, 1.0)
            && header_partition_matches(&clean_window, &clean_returned, false, 1.0)
            && fixed_header_controls(&clean_compact, &clean_expanded)
            && clean_returned == clean_compact
            && expanded_grid.session_grid == Some(expanded_grid.grid)
            && restored_grid.session_grid == Some(restored_grid.grid)
            && clean_window.firstResponder().is_some_and(|r| {
                std::ptr::eq::<objc2::runtime::AnyObject>(r.as_ref(), clean_pane.as_ref())
            }),
        format!(
            "before_order={clean_before_order:?}, compact={clean_compact:?}, expanded={clean_expanded:?}, returned={clean_returned:?}, grid={:?}/{:?} -> {:?}/{:?}",
            expanded_grid.grid,
            expanded_grid.session_grid,
            restored_grid.grid,
            restored_grid.session_grid
        ),
    );
    expect(
        "one session defaults to a compact draggable header and always-show restores expanded controls",
        clean_default.count == 1
            && clean_default.tab_widths_milli.is_empty()
            && clean_default.plus_rect_milli.2 == 0
            && clean_default.overview_rect_milli.2 == 0
            && clean_default_ax
                == [
                    (0, true, true),
                    (-1, true, true),
                    (-3, true, true),
                    (-2, false, true),
                ]
            && clean_always.tab_widths_milli == [180_000]
            && clean_always.plus_rect_milli.2 == 34_000
            && clean_always.overview_rect_milli.2 == 0
            && clean_always_ax
                == [
                    (0, false, true),
                    (-1, false, true),
                    (-3, true, true),
                    (-2, false, true),
                ]
            && clean_restored.tab_widths_milli.is_empty()
            && clean_pane.bounds() == clean_bounds,
        format!(
            "default={clean_default:?}/{clean_default_ax:?}, always={clean_always:?}/{clean_always_ax:?}, restored={clean_restored:?}, bounds={clean_bounds:?}->{:?}",
            clean_pane.bounds()
        ),
    );
    let clean_header = mt_shell::window_background::tab_header_view_for_probe(&clean_window)
        .expect("compact header");
    clean_header.setNeedsDisplay(false);
    assert!(mt_shell::window_background::set_external_drop_preview_for_probe(&clean_window, true));
    let preview_invalidated = clean_header.needsDisplay();
    let preview_geometry = header_geometry(&clean_window, &clean_pane);
    let preview = mt_shell::window_background::tab_header_snapshot(&clean_window);
    assert!(mt_shell::window_background::set_external_drop_preview_for_probe(&clean_window, false));
    expect(
        "external drop preview fits the compact band without resizing the window or terminal",
        preview_invalidated
            && preview_geometry == clean_compact
            && preview.tab_widths_milli.len() == 1
            && preview.tab_height_milli <= preview.band_height_milli
            && preview.plus_rect_milli.1 >= 0
            && preview.plus_rect_milli.1 + preview.plus_rect_milli.3 <= preview.band_height_milli
            && header_geometry(&clean_window, &clean_pane) == clean_compact
            && mt_shell::window_background::tab_header_snapshot(&clean_window)
                .tab_widths_milli
                .is_empty(),
        format!("preview={preview:?}, geometry={preview_geometry:?}"),
    );
    let mut clean_cycles_ok = true;
    for cycle in 0..6 {
        let clean_second = make_pane(mtm, &ctx, clean_frame);
        assert!(mt_shell::window_background::append_tab(
            &clean_window,
            &clean_second,
            mtm,
            "compact-cycle"
        ));
        let expanded = header_geometry(&clean_window, &clean_second);
        clean_cycles_ok &= header_partition_matches(&clean_window, &expanded, true, 1.0)
            && fixed_header_controls(&clean_compact, &expanded)
            && mt_shell::window_background::tab_count(&clean_window) == 2;
        assert!(mt_shell::window_background::close_tab_for_probe(
            &clean_window,
            1
        ));
        let compact = header_geometry(&clean_window, &clean_pane);
        let grid = clean_pane.resize_snapshot();
        clean_cycles_ok &= compact == clean_compact
            && mt_shell::window_background::tab_count(&clean_window) == 1
            && grid.session_grid == Some(grid.grid)
            && clean_window.firstResponder().is_some_and(|r| {
                std::ptr::eq::<objc2::runtime::AnyObject>(r.as_ref(), clean_pane.as_ref())
            });
        assert!(
            clean_cycles_ok,
            "compact cycle {cycle}: expanded={expanded:?}, returned={compact:?}"
        );
    }
    expect(
        "repeated 1-to-2-to-1 transitions preserve outer geometry, controls, focus and the live grid",
        clean_cycles_ok,
        format!("compact={clean_compact:?}"),
    );
    let mut zoom_geometry_ok = true;
    for zoom in [0.9, 1.3, 1.0] {
        mt_shell::settings_ui::write_ui_scale_for_probe(zoom);
        let compact = header_geometry(&clean_window, &clean_pane);
        mt_shell::settings_ui::write_always_show_tabs_for_probe(true);
        let expanded = header_geometry(&clean_window, &clean_pane);
        zoom_geometry_ok &= header_partition_matches(&clean_window, &compact, false, zoom)
            && header_partition_matches(&clean_window, &expanded, true, zoom)
            && fixed_header_controls(&compact, &expanded);
        mt_shell::settings_ui::write_always_show_tabs_for_probe(false);
        zoom_geometry_ok &= header_geometry(&clean_window, &clean_pane) == compact;
    }
    expect(
        "compact and expanded headers stay pixel-aligned at minimum, maximum and default UI scale",
        zoom_geometry_ok,
        format!("returned={:?}", header_geometry(&clean_window, &clean_pane)),
    );
    clean_window.close();
    expect(
        "the focused pane exposes Window menu's Show All Tabs responder action",
        pane_two.respondsToSelector(objc2::sel!(showAllTabs:)),
        format!(
            "responds={}",
            pane_two.respondsToSelector(objc2::sel!(showAllTabs:))
        ),
    );
    let ax_selected_first =
        mt_shell::window_background::perform_accessibility_tab_action_for_probe(&window, 0);
    let ax_first_state = mt_shell::window_background::tab_header_snapshot(&window);
    let ax_selected_second =
        mt_shell::window_background::perform_accessibility_tab_action_for_probe(&window, 1);
    let ax_second_state = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "accessibility tab controls dispatch through AppKit target/action",
        ax_selected_first
            && ax_first_state.selected == Some(0)
            && ax_selected_second
            && ax_second_state.selected == Some(1),
        format!(
            "first_action={ax_selected_first} first={:?}, second_action={ax_selected_second} second={:?}",
            ax_first_state.selected, ax_second_state.selected,
        ),
    );

    // The restored stable layer is published before its display link is created. Closing in
    // that one-run-loop gap must cancel the retained selector instead of resurrecting a
    // GPU presentation source on a retained closed NSWindow.
    let immediate_close_window = make_window(mtm);
    let immediate_close_a = make_pane(mtm, &ctx, frame);
    let immediate_close_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&immediate_close_window, &immediate_close_a, mtm);
    immediate_close_window.makeKeyAndOrderFront(None);
    immediate_close_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &immediate_close_window,
        &immediate_close_b,
        mtm,
        "pending-close",
    ));
    let resume_was_armed = immediate_close_b.display_link_resume_armed_for_test();
    let ticks_before_close = immediate_close_b.resize_snapshot().display_ticks;
    immediate_close_window.close();
    pump(0.2);
    expect(
        "closing before deferred activation cannot resurrect a display link",
        resume_was_armed
            && !immediate_close_a.display_link_resident_for_test()
            && !immediate_close_b.display_link_resident_for_test()
            && !immediate_close_b.display_link_resume_armed_for_test()
            && immediate_close_b.resize_snapshot().display_ticks == ticks_before_close,
        format!(
            "armed={resume_was_armed}, links={}/{}, still_armed={}, ticks={ticks_before_close}->{}",
            immediate_close_a.display_link_resident_for_test(),
            immediate_close_b.display_link_resident_for_test(),
            immediate_close_b.display_link_resume_armed_for_test(),
            immediate_close_b.resize_snapshot().display_ticks,
        ),
    );

    // Closing after the zero-delay resume but before its 50 ms verifier is a distinct
    // lifecycle edge: the verifier itself must be cancelled, not merely taught to return.
    let verify_close_window = make_window(mtm);
    let verify_close_a = make_pane(mtm, &ctx, frame);
    let verify_close_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&verify_close_window, &verify_close_a, mtm);
    verify_close_window.makeKeyAndOrderFront(None);
    verify_close_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &verify_close_window,
        &verify_close_b,
        mtm,
        "verifier-close",
    ));
    unsafe {
        let _: () = objc2::msg_send![&*verify_close_b, resumeDisplayLinkAfterTabActivation];
    }
    let verifier_was_armed = verify_close_b.display_link_verify_armed_for_test();
    let verifier_ticks_before_close = verify_close_b.resize_snapshot().display_ticks;
    verify_close_window.close();
    pump(0.2);
    expect(
        "closing after activation resume cancels its delayed liveness verifier",
        verifier_was_armed
            && !verify_close_a.display_link_resident_for_test()
            && !verify_close_b.display_link_resident_for_test()
            && !verify_close_b.display_link_verify_armed_for_test()
            && verify_close_b.resize_snapshot().display_ticks == verifier_ticks_before_close,
        format!(
            "armed={verifier_was_armed}, links={}/{}, verify={}, ticks={verifier_ticks_before_close}->{}",
            verify_close_a.display_link_resident_for_test(),
            verify_close_b.display_link_resident_for_test(),
            verify_close_b.display_link_verify_armed_for_test(),
            verify_close_b.resize_snapshot().display_ticks,
        ),
    );

    // Live resize owns presentation transactionally. A queued tab-activation callback
    // must not create a periodic source until the matching end selector restores it.
    let resize_window = make_window(mtm);
    let resize_a = make_pane(mtm, &ctx, frame);
    let resize_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&resize_window, &resize_a, mtm);
    resize_window.makeKeyAndOrderFront(None);
    resize_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &resize_window,
        &resize_b,
        mtm,
        "pending-resize",
    ));
    let resize_resume_was_armed = resize_b.display_link_resume_armed_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*resize_b, viewWillStartLiveResize];
    }
    pump(0.1);
    let stayed_down_during_resize = !resize_b.display_link_resident_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*resize_b, viewDidEndLiveResize];
    }
    pump_until(2.0, || resize_b.display_link_resident_for_test());
    expect(
        "deferred tab activation yields display-link ownership to live resize",
        resize_resume_was_armed
            && stayed_down_during_resize
            && resize_b.display_link_resident_for_test()
            && resize_b.display_link_paused_for_test() == Some(false),
        format!(
            "armed={resize_resume_was_armed}, during_down={stayed_down_during_resize}, after_link={}, paused={:?}",
            resize_b.display_link_resident_for_test(),
            resize_b.display_link_paused_for_test(),
        ),
    );
    resize_window.close();

    // Repeat with the zero-delay resume already complete. The pending verifier must
    // surrender ownership to live resize as eagerly as the periodic source itself.
    let verify_resize_window = make_window(mtm);
    let verify_resize_a = make_pane(mtm, &ctx, frame);
    let verify_resize_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&verify_resize_window, &verify_resize_a, mtm);
    verify_resize_window.makeKeyAndOrderFront(None);
    verify_resize_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &verify_resize_window,
        &verify_resize_b,
        mtm,
        "verifier-resize",
    ));
    unsafe {
        let _: () = objc2::msg_send![&*verify_resize_b, resumeDisplayLinkAfterTabActivation];
    }
    let resize_verifier_was_armed = verify_resize_b.display_link_verify_armed_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*verify_resize_b, viewWillStartLiveResize];
    }
    let resize_verifier_cancelled = !verify_resize_b.display_link_verify_armed_for_test();
    pump(0.1);
    let verifier_stayed_down = !verify_resize_b.display_link_resident_for_test();
    unsafe {
        let _: () = objc2::msg_send![&*verify_resize_b, viewDidEndLiveResize];
    }
    pump_until(2.0, || verify_resize_b.display_link_resident_for_test());
    expect(
        "an armed activation verifier yields exclusive presentation to live resize",
        resize_verifier_was_armed
            && resize_verifier_cancelled
            && verifier_stayed_down
            && verify_resize_b.display_link_resident_for_test(),
        format!(
            "armed={resize_verifier_was_armed}, cancelled={resize_verifier_cancelled}, during_down={verifier_stayed_down}, after_link={}",
            verify_resize_b.display_link_resident_for_test(),
        ),
    );
    verify_resize_window.close();

    // A minimized/ordered-out window can legitimately submit no frames. The liveness
    // verifier must stop instead of interpreting occlusion or synchronized output as a
    // dead display source and polling every 50 ms.
    let occluded_verify_window = make_window(mtm);
    let occluded_verify_a = make_pane(mtm, &ctx, frame);
    let occluded_verify_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&occluded_verify_window, &occluded_verify_a, mtm);
    occluded_verify_window.makeKeyAndOrderFront(None);
    occluded_verify_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &occluded_verify_window,
        &occluded_verify_b,
        mtm,
        "verifier-occluded",
    ));
    unsafe {
        let _: () = objc2::msg_send![&*occluded_verify_b, resumeDisplayLinkAfterTabActivation];
    }
    let occluded_verifier_was_armed = occluded_verify_b.display_link_verify_armed_for_test();
    occluded_verify_b.set_window_visible_for_test(false);
    occluded_verify_window.orderOut(None);
    pump(0.2);
    let occluded_verifier_stopped = !occluded_verify_b.display_link_verify_armed_for_test();
    let occluded_verify_waiting =
        occluded_verify_b.display_link_verify_waiting_for_visibility_for_test();
    let occluded_ticks = occluded_verify_b.frame_counts().1;
    let occluded_verifications = occluded_verify_b.display_link_verifications_for_test();
    occluded_verify_window.makeKeyAndOrderFront(None);
    occluded_verify_b.set_window_visible_for_test(true);
    occluded_verify_b.sync_window_state_for_test();
    pump_until(2.0, || occluded_verify_b.frame_counts().1 > occluded_ticks);
    let occluded_verifier_rescheduled =
        occluded_verify_b.display_link_verifications_for_test() > occluded_verifications;
    expect(
        "occlusion stops activation verification until the visibility edge resumes it",
        occluded_verifier_was_armed
            && occluded_verifier_stopped
            && occluded_verify_waiting
            && occluded_verifier_rescheduled
            && occluded_verify_b.frame_counts().1 > occluded_ticks
            && occluded_verify_b.display_link_resident_for_test(),
        format!(
            "armed={occluded_verifier_was_armed}, stopped={occluded_verifier_stopped}, waiting={occluded_verify_waiting}, rescheduled={occluded_verifier_rescheduled}, ticks={occluded_ticks}->{}, resident={}",
            occluded_verify_b.frame_counts().1,
            occluded_verify_b.display_link_resident_for_test(),
        ),
    );
    occluded_verify_window.close();

    // The native session retains its source NSWindow. Closing that source must clear
    // the process-local drag token so the eventual outside-drop callback cannot bring a
    // torn-down single-tab window back to life.
    let closed_drag_window = make_window(mtm);
    let closed_drag_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&closed_drag_window, &closed_drag_pane, mtm);
    closed_drag_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::arm_native_tab_drag_for_probe(
        &closed_drag_window,
        0,
    ));
    closed_drag_window.close();
    pump(0.1);
    assert!(mt_shell::window_background::finish_native_tab_drag_for_probe(&closed_drag_window,));
    pump(0.1);
    expect(
        "a retained native drag cannot resurrect its closed source window",
        !closed_drag_window.isVisible() && !closed_drag_pane.display_link_resident_for_test(),
        format!(
            "visible={}, link={}",
            closed_drag_window.isVisible(),
            closed_drag_pane.display_link_resident_for_test(),
        ),
    );

    // Detaching a hidden split restores fresh live layers in a second window. Both panes
    // must keep translucent compositing; neither may reuse a retired placeholder, borrow
    // the source window's still-live layer, or leave one split sibling suspended.
    let hidden_detach_source = make_window(mtm);
    let hidden_detach_a = make_pane(mtm, &ctx, frame);
    let hidden_detach_b = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&hidden_detach_source, &hidden_detach_a, mtm);
    hidden_detach_source.makeKeyAndOrderFront(None);
    hidden_detach_a.start_display_link();
    assert!(mt_shell::window_background::append_tab(
        &hidden_detach_source,
        &hidden_detach_b,
        mtm,
        "hidden-detach",
    ));
    pump_until(2.0, || hidden_detach_b.display_link_resident_for_test());
    hidden_detach_b.split_right_for_probe();
    pump(0.1);
    let mut hidden_detach_panes = Vec::new();
    if let Some(content) = hidden_detach_source.contentView() {
        collect_panes(&content, &mut hidden_detach_panes);
    }
    let hidden_detach_peer = hidden_detach_panes
        .iter()
        .find(|pane| {
            !std::ptr::eq(&***pane, &*hidden_detach_a) && !std::ptr::eq(&***pane, &*hidden_detach_b)
        })
        .cloned();
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
    hidden_detach_b.adopt_settings_for_test();
    if let Some(peer) = hidden_detach_peer.as_ref() {
        peer.adopt_settings_for_test();
    }
    assert!(mt_shell::window_background::select_tab(
        &hidden_detach_source,
        0,
    ));
    let detached_layer_ids = hidden_detach_peer.as_ref().map(|peer| {
        [
            hidden_detach_b.drawable_layer_identity_for_test(),
            peer.drawable_layer_identity_for_test(),
        ]
    });
    let hidden_detach_destination = mt_shell::app::detach_tab_for_probe(&hidden_detach_source, 1);
    pump_until(2.0, || {
        hidden_detach_b.display_link_resident_for_test()
            && hidden_detach_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test())
    });
    let hidden_detach_ok = hidden_detach_destination
        .as_ref()
        .zip(hidden_detach_peer.as_ref())
        .is_some_and(|(destination, peer)| {
            let destination_number = destination.windowNumber();
            let current_ids = [
                hidden_detach_b.drawable_layer_identity_for_test(),
                peer.drawable_layer_identity_for_test(),
            ];
            hidden_detach_a
                .window()
                .is_some_and(|owner| owner.windowNumber() == hidden_detach_source.windowNumber())
                && hidden_detach_b
                    .window()
                    .is_some_and(|owner| owner.windowNumber() == destination_number)
                && peer
                    .window()
                    .is_some_and(|owner| owner.windowNumber() == destination_number)
                && hidden_detach_b.display_link_resident_for_test()
                && peer.display_link_resident_for_test()
                && !hidden_detach_b.drawable_layer_opaque_for_test()
                && !peer.drawable_layer_opaque_for_test()
                && hidden_detach_b.drawable_layer_background_alpha_for_test() == Some(0.0)
                && peer.drawable_layer_background_alpha_for_test() == Some(0.0)
                && current_ids[0] != current_ids[1]
                && current_ids
                    .iter()
                    .all(|id| *id != hidden_detach_a.drawable_layer_identity_for_test())
                && detached_layer_ids.is_some_and(|before| current_ids == before)
        });
    expect(
        "detaching a hidden translucent split keeps both stable layers in only the new window",
        hidden_detach_ok,
        format!(
            "destination={}, peer={}, owners={:?}/{:?}/{:?}, links={}/{}, opaque={}/{}, alpha={:?}/{:?}, ids={detached_layer_ids:?}->{:?}",
            hidden_detach_destination.is_some(),
            hidden_detach_peer.is_some(),
            hidden_detach_a.window().map(|owner| owner.windowNumber()),
            hidden_detach_b.window().map(|owner| owner.windowNumber()),
            hidden_detach_peer
                .as_ref()
                .and_then(|peer| peer.window())
                .map(|owner| owner.windowNumber()),
            hidden_detach_b.display_link_resident_for_test(),
            hidden_detach_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test()),
            hidden_detach_b.drawable_layer_opaque_for_test(),
            hidden_detach_peer
                .as_ref()
                .is_some_and(|peer| peer.drawable_layer_opaque_for_test()),
            hidden_detach_b.drawable_layer_background_alpha_for_test(),
            hidden_detach_peer
                .as_ref()
                .and_then(|peer| peer.drawable_layer_background_alpha_for_test()),
            hidden_detach_peer.as_ref().map(|peer| [
                hidden_detach_b.drawable_layer_identity_for_test(),
                peer.drawable_layer_identity_for_test(),
            ]),
        ),
    );
    if let Some(destination) = hidden_detach_destination.as_ref() {
        destination.close();
    }
    hidden_detach_source.close();
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(1.0));

    // Cmd-T may arrive while a non-terminal Settings-style panel owns key/main. A retained
    // closed terminal can still have a custom controller, so raw `app.windows()` order is
    // not a liveness predicate and must not resurrect it.
    let retained_closed = make_window(mtm);
    let retained_closed_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&retained_closed, &retained_closed_pane, mtm);
    retained_closed.orderFront(None);
    let live_front = make_window(mtm);
    let live_front_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&live_front, &live_front_pane, mtm);
    live_front.orderFront(None);
    retained_closed.close();
    let settings_like_panel = make_window(mtm);
    settings_like_panel.makeKeyAndOrderFront(None);
    pump(0.1);
    let resolved_parent = mt_shell::app::tab_parent_window_number_for_probe(mtm);
    expect(
        "menu New Tab ignores retained closed windows and resolves the frontmost live terminal",
        resolved_parent == Some(live_front.windowNumber())
            && !retained_closed.isVisible()
            && live_front_pane.window().is_some(),
        format!(
            "resolved={resolved_parent:?}, live={}, retained_closed_visible={}",
            live_front.windowNumber(),
            retained_closed.isVisible(),
        ),
    );
    settings_like_panel.close();
    live_front.close();
    window.makeKeyAndOrderFront(None);

    let first_hidden = pane_one.resize_snapshot();
    let second_selected = pane_two.resize_snapshot();
    expect(
        "only the selected custom tab owns a full drawable and running clock",
        first_hidden.drawable_pixels == [1.0, 1.0]
            && second_selected.drawable_pixels[0] > 1.0
            && second_selected.drawable_pixels[1] > 1.0
            && !pane_one.display_link_resident_for_test()
            && pane_one.retained_in_flight_frames_for_test() == 0
            && pane_one.drawable_device_resident_for_test()
            && pane_one.drawable_layer_has_contents_for_test()
            && !pane_one.drawable_layer_attached_for_test()
            && pane_one.dormant_backing_layer_attached_for_test()
            && pane_two.drawable_device_resident_for_test()
            && pane_two.drawable_layer_attached_for_test()
            && pane_two.display_link_resident_for_test()
            && pane_two.display_link_paused_for_test() == Some(false),
        format!(
            "hidden {:?}/link={}/{} retained frames/device={}, selected {:?}/{:?}/link={}/device={}",
            first_hidden.drawable_pixels,
            pane_one.display_link_resident_for_test(),
            pane_one.retained_in_flight_frames_for_test(),
            pane_one.drawable_device_resident_for_test(),
            second_selected.drawable_pixels,
            pane_two.display_link_paused_for_test(),
            pane_two.display_link_resident_for_test(),
            pane_two.drawable_device_resident_for_test(),
        ),
    );

    // Focus reporting is a PTY protocol, not merely an AppKit responder detail. A hidden
    // custom tab shares the selected tab's key NSWindow, so the exact DECSET 1004 bytes
    // prove selection is part of focus ownership and that the new responder is installed
    // before its state is synchronized.
    let focus_reports = dir_two.join("focus-reports.bin");
    pane_two.force_window_key_for_test();
    insert_text(
        &pane_two,
        &format!(
            "stty raw -echo; printf '\\033[?1004h'; dd bs=1 count=9 of={} 2>/dev/null; stty sane\n",
            shell_quote(&focus_reports),
        ),
    );
    pump_until(5.0, || {
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 3)
    });
    let focus_in_ready =
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 3);
    assert!(mt_shell::window_background::select_tab(&window, 0));
    pump_until(5.0, || {
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 6)
    });
    let focus_out_ready =
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 6);
    assert!(mt_shell::window_background::select_tab(&window, 1));
    pump_until(5.0, || {
        std::fs::metadata(&focus_reports).is_ok_and(|metadata| metadata.len() >= 9)
    });
    let focus_bytes = std::fs::read(&focus_reports).unwrap_or_default();
    expect(
        "DECSET 1004 follows custom-tab selection with exact focus-in/out ordering",
        focus_in_ready && focus_out_ready && focus_bytes.as_slice() == b"\x1b[I\x1b[O\x1b[I",
        format!("bytes={focus_bytes:?}"),
    );

    let first_own_dormant_layer = pane_one.drawable_layer_identity_for_test();
    let second_live_layer = pane_two.drawable_layer_identity_for_test();
    let first_ticks_before_switch = pane_one.frame_counts().1;
    let claimed = send_command_digit(&window, "1", 18);
    pump(0.25);
    let header = mt_shell::window_background::tab_header_snapshot(&window);
    let first_selected = pane_one.resize_snapshot();
    let second_hidden = pane_two.resize_snapshot();
    expect(
        "Command-1 switches the custom controller without changing NSWindow",
        claimed
            && header.selected == Some(0)
            && pane_one
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
            && pane_two
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
            && first_selected.drawable_pixels[0] > 1.0
            && second_hidden.drawable_pixels == [1.0, 1.0]
            && pane_one.display_link_resident_for_test()
            && pane_one.display_link_paused_for_test() == Some(false)
            && pane_one.frame_counts().1 > first_ticks_before_switch
            && !pane_two.display_link_resident_for_test()
            && pane_two.retained_in_flight_frames_for_test() == 0
            && pane_one.drawable_device_resident_for_test()
            && pane_one.drawable_layer_has_contents_for_test()
            && pane_one.drawable_layer_attached_for_test()
            && pane_one.drawable_layer_frame_for_test()[2] == first_selected.bounds_points[0]
            && pane_one.drawable_layer_frame_for_test()[3] == first_selected.bounds_points[1]
            && pane_one.drawable_layer_identity_for_test() == first_own_dormant_layer
            && pane_one.drawable_layer_identity_for_test()
                != pane_two.drawable_layer_identity_for_test()
            && pane_two.drawable_layer_identity_for_test() == second_live_layer
            && pane_two.drawable_device_resident_for_test()
            && pane_two.drawable_layer_has_contents_for_test()
            && !pane_two.drawable_layer_attached_for_test()
            && pane_two.dormant_backing_layer_attached_for_test(),
        format!(
            "claimed={claimed}, header={header:?}, drawables {:?}/{:?}, links={}/{}, selected paused={:?}, ticks={first_ticks_before_switch}->{}, hidden retained={}, devices={}/{}, layers={}/{}, frames={:?}/{:?}, ids={first_own_dormant_layer}/{second_live_layer}->{}/{}, hidden_backing={}",
            first_selected.drawable_pixels,
            second_hidden.drawable_pixels,
            pane_one.display_link_resident_for_test(),
            pane_two.display_link_resident_for_test(),
            pane_one.display_link_paused_for_test(),
            pane_one.frame_counts().1,
            pane_two.retained_in_flight_frames_for_test(),
            pane_one.drawable_device_resident_for_test(),
            pane_two.drawable_device_resident_for_test(),
            pane_one.drawable_layer_attached_for_test(),
            pane_two.drawable_layer_attached_for_test(),
            pane_one.drawable_layer_frame_for_test(),
            pane_two.drawable_layer_frame_for_test(),
            pane_one.drawable_layer_identity_for_test(),
            pane_two.drawable_layer_identity_for_test(),
            pane_two.dormant_backing_layer_attached_for_test(),
        ),
    );

    let hidden_ticks = second_hidden.display_ticks;
    pump(0.2);
    let second_still_hidden = pane_two.resize_snapshot();
    expect(
        "the hidden custom tab emits no presentation ticks",
        second_still_hidden.display_ticks == hidden_ticks
            && !pane_two.display_link_resident_for_test(),
        format!(
            "ticks {hidden_ticks}->{}, link={}",
            second_still_hidden.display_ticks,
            pane_two.display_link_resident_for_test(),
        ),
    );

    // Recreating a Metal display link after removing the sole source from a layer has
    // historically been vulnerable to silently dead clocks. Exercise both directions
    // repeatedly: exactly one source must exist, the selected pane must tick, and the
    // hidden pane must remain completely presentation-free on every cycle.
    let mut repeated_switches_ok = true;
    for cycle in 0..8 {
        // The previous assertion leaves tab 0 selected, so every iteration must perform
        // a real transition instead of requiring a fresh submission from a no-op select.
        let selected = (cycle + 1) % 2;
        let (selected_pane, hidden_pane) = if selected == 0 {
            (&pane_one, &pane_two)
        } else {
            (&pane_two, &pane_one)
        };
        let before_ticks = selected_pane.resize_snapshot().display_ticks;
        repeated_switches_ok &= mt_shell::window_background::select_tab(&window, selected);
        pump_until(2.0, || {
            selected_pane.resize_snapshot().display_ticks > before_ticks
                && selected_pane.display_link_resident_for_test()
                && selected_pane.display_link_paused_for_test() == Some(false)
                && selected_pane.drawable_layer_identity_for_test()
                    != hidden_pane.drawable_layer_identity_for_test()
                && !hidden_pane.display_link_resident_for_test()
                && hidden_pane.resize_snapshot().drawable_pixels == [1.0, 1.0]
                && hidden_pane.retained_in_flight_frames_for_test() == 0
        });
        repeated_switches_ok &= selected_pane.resize_snapshot().display_ticks > before_ticks
            && selected_pane.display_link_resident_for_test()
            && selected_pane.drawable_layer_identity_for_test()
                != hidden_pane.drawable_layer_identity_for_test()
            && !hidden_pane.display_link_resident_for_test();
    }
    repeated_switches_ok &= mt_shell::window_background::select_tab(&window, 0);
    pump_until(2.0, || {
        pane_one.display_link_resident_for_test()
            && pane_one.display_link_paused_for_test() == Some(false)
            && !pane_two.display_link_resident_for_test()
    });
    expect(
        "repeated custom-tab switches recreate exactly one live display link",
        repeated_switches_ok
            && pane_one.display_link_resident_for_test()
            && !pane_two.display_link_resident_for_test(),
        format!(
            "ok={repeated_switches_ok}, links={}/{}, ticks={}/{}",
            pane_one.display_link_resident_for_test(),
            pane_two.display_link_resident_for_test(),
            pane_one.resize_snapshot().display_ticks,
            pane_two.resize_snapshot().display_ticks,
        ),
    );

    // A hidden native tab used to keep its own first responder because it was another
    // NSWindow. In the custom architecture the retained focus identity must provide the
    // equivalent title ownership without allowing that background tab to rename the one
    // public window.
    insert_text(&pane_two, "printf '\\033]2;hidden-updated\\007'\n");
    pump_until(5.0, || {
        mt_shell::window_background::tab_header_snapshot(&window)
            .labels
            .get(1)
            .is_some_and(|label| label == "hidden-updated")
    });
    let hidden_title_header = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "the remembered pane keeps a hidden tab title live without changing the NSWindow title",
        hidden_title_header.labels.get(1).map(String::as_str) == Some("hidden-updated")
            && window.title().to_string() == name_one,
        format!(
            "labels={:?}, window_title={}",
            hidden_title_header.labels,
            window.title()
        ),
    );

    pane_one.split_right_for_probe();
    pump(0.1);
    let mut live_panes = Vec::new();
    if let Some(content) = window.contentView() {
        collect_panes(&content, &mut live_panes);
    }
    let split_peer = live_panes
        .iter()
        .find(|pane| !std::ptr::eq(&***pane, &*pane_one) && !std::ptr::eq(&***pane, &*pane_two))
        .cloned();
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
    pane_one.adopt_settings_for_test();
    pane_two.adopt_settings_for_test();
    if let Some(peer) = split_peer.as_ref() {
        peer.adopt_settings_for_test();
    }
    if let Some(peer) = split_peer.as_ref() {
        window.makeFirstResponder(Some(peer));
    }
    assert!(mt_shell::window_background::select_tab(&window, 1));
    pump_until(2.0, || {
        pane_two.display_link_resident_for_test()
            && !pane_one.display_link_resident_for_test()
            && split_peer
                .as_ref()
                .is_some_and(|peer| !peer.display_link_resident_for_test())
    });
    let split_hidden_ok = split_peer.as_ref().is_some_and(|peer| {
        pane_one.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && peer.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && pane_one.drawable_device_resident_for_test()
            && peer.drawable_device_resident_for_test()
            && pane_one.drawable_layer_has_contents_for_test()
            && peer.drawable_layer_has_contents_for_test()
            && !pane_one.drawable_layer_attached_for_test()
            && !peer.drawable_layer_attached_for_test()
            && pane_one.dormant_backing_layer_attached_for_test()
            && peer.dormant_backing_layer_attached_for_test()
            && pane_one.retained_in_flight_frames_for_test() == 0
            && peer.retained_in_flight_frames_for_test() == 0
            && !pane_one.drawable_layer_opaque_for_test()
            && !peer.drawable_layer_opaque_for_test()
    });
    expect(
        "every pane in a hidden split tab releases its presentation residency",
        split_hidden_ok,
        format!(
            "hidden={:?}/{:?}, devices={}/{}, layers={}/{}",
            pane_one.resize_snapshot().drawable_pixels,
            split_peer
                .as_ref()
                .map(|peer| peer.resize_snapshot().drawable_pixels),
            pane_one.drawable_device_resident_for_test(),
            split_peer
                .as_ref()
                .is_some_and(|peer| peer.drawable_device_resident_for_test()),
            pane_one.drawable_layer_attached_for_test(),
            split_peer
                .as_ref()
                .is_some_and(|peer| peer.drawable_layer_attached_for_test()),
        ),
    );
    assert!(mt_shell::window_background::select_tab(&window, 0));
    pump_until(2.0, || {
        pane_one.display_link_resident_for_test()
            && split_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test())
            && !pane_two.display_link_resident_for_test()
    });
    let restored_focus = window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok());
    let split_restored_ok = split_peer.as_ref().is_some_and(|peer| {
        let first = pane_one.drawable_layer_identity_for_test();
        let second = peer.drawable_layer_identity_for_test();
        pane_one.resize_snapshot().drawable_pixels[0] > 1.0
            && peer.resize_snapshot().drawable_pixels[0] > 1.0
            && pane_one.display_link_resident_for_test()
            && peer.display_link_resident_for_test()
            && pane_one.drawable_device_resident_for_test()
            && peer.drawable_device_resident_for_test()
            && pane_one.drawable_layer_attached_for_test()
            && peer.drawable_layer_attached_for_test()
            && !pane_one.drawable_layer_opaque_for_test()
            && !peer.drawable_layer_opaque_for_test()
            && pane_one.drawable_layer_background_alpha_for_test() == Some(0.0)
            && peer.drawable_layer_background_alpha_for_test() == Some(0.0)
            && first != second
            && first != pane_two.drawable_layer_identity_for_test()
            && second != pane_two.drawable_layer_identity_for_test()
            && !pane_two.display_link_resident_for_test()
    });
    expect(
        "restoring an asymmetric split attaches each pane's own live layer",
        split_restored_ok,
        format!(
            "drawables={:?}/{:?}, ids={}/{}, hidden_id={}, links={}/{}/{}",
            pane_one.resize_snapshot().drawable_pixels,
            split_peer
                .as_ref()
                .map(|peer| peer.resize_snapshot().drawable_pixels),
            pane_one.drawable_layer_identity_for_test(),
            split_peer
                .as_ref()
                .map_or(0, |peer| peer.drawable_layer_identity_for_test()),
            pane_two.drawable_layer_identity_for_test(),
            pane_one.display_link_resident_for_test(),
            split_peer
                .as_ref()
                .is_some_and(|peer| peer.display_link_resident_for_test()),
            pane_two.display_link_resident_for_test(),
        ),
    );
    expect(
        "switching tabs restores the exact focused split pane",
        split_peer.as_ref().is_some_and(|peer| {
            restored_focus
                .as_ref()
                .is_some_and(|focused| std::ptr::eq(&**focused, &**peer))
        }),
        format!(
            "split_peer={}, restored={}",
            split_peer.is_some(),
            restored_focus.is_some()
        ),
    );
    mt_gpu::settings_store::shared()
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(1.0));
    pane_one.adopt_settings_for_test();
    pane_two.adopt_settings_for_test();
    if let Some(peer) = split_peer.as_ref() {
        peer.adopt_settings_for_test();
    }

    pane_one.force_active_for_test();
    pane_two.force_active_for_test();
    let workspace = NSWorkspace::sharedWorkspace();
    unsafe {
        workspace
            .notificationCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
    }
    pump(0.2);
    expect(
        "display wake does not reacquire the hidden tab's large drawable",
        pane_two.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && !pane_two.display_link_resident_for_test(),
        format!(
            "drawable {:?}, link={}, paused {:?}",
            pane_two.resize_snapshot().drawable_pixels,
            pane_two.display_link_resident_for_test(),
            pane_two.display_link_paused_for_test(),
        ),
    );

    let background_was_only_pane = pane_two.is_only_pane_for_probe();
    mt_shell::window_background::request_surface_close_for_probe(&pane_two);
    pump(0.1);
    let exact_background_close = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "a background shell exit closes its own stable tab, never the selected tab",
        background_was_only_pane
            && mt_shell::window_background::tab_count(&window) == 1
            && pane_two.window().is_none()
            && pane_one.window().is_some()
            && exact_background_close.selected == Some(0),
        format!("header={exact_background_close:?}"),
    );

    let pane_two = make_pane(mtm, &ctx, frame);
    assert!(mt_shell::window_background::append_tab(
        &window, &pane_two, mtm, &name_two,
    ));
    window.makeFirstResponder(Some(&pane_two));
    start_pane(&pane_two, &dir_two);
    assert!(mt_shell::window_background::select_tab(&window, 0));

    mt_shell::tabmenu::apply_rename(&window, "  Renamed tab  ");
    pump(0.3);
    let renamed = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "rename is pinned to the selected custom tab",
        renamed
            .labels
            .first()
            .is_some_and(|label| label == "Renamed tab")
            && window.title().to_string() == "Renamed tab",
        format!(
            "header={renamed:?}, window={:?}",
            window.title().to_string()
        ),
    );
    mt_shell::tabmenu::apply_rename(&window, "  ");
    pump(0.3);
    let restored = mt_shell::window_background::tab_header_snapshot(&window);
    expect(
        "clearing a rename restores the live folder title",
        restored
            .labels
            .first()
            .is_some_and(|label| label == &name_one)
            && window.title().to_string() == name_one,
        format!(
            "header={restored:?}, window={:?}",
            window.title().to_string()
        ),
    );

    let closing_layer_ids = split_peer.as_ref().map(|peer| {
        [
            pane_one.drawable_layer_identity_for_test(),
            peer.drawable_layer_identity_for_test(),
        ]
    });
    let survivor_ticks_before_close = pane_two.frame_counts().1;
    let closed = mt_shell::window_background::close_selected_tab(&window);
    let close_motion = mt_shell::window_background::tab_header_snapshot(&window);
    pump_until(2.0, || {
        pane_two.display_link_resident_for_test()
            && pane_two.display_link_paused_for_test() == Some(false)
            && pane_two.frame_counts().1 > survivor_ticks_before_close
    });
    let after_close = mt_shell::window_background::tab_header_snapshot(&window);
    let removed_from_window = pane_one.window().is_none();
    expect(
        "closing from two tabs enters the clean single-session header without stale motion",
        !close_motion.motion_active
            && close_motion.moving_tabs == 0
            && !close_motion.plus_moving
            && close_motion.tab_widths_milli.is_empty()
            && close_motion.plus_rect_milli.2 == 0
            && close_motion.overview_rect_milli.2 == 0,
        format!("motion={close_motion:?}"),
    );
    expect(
        "closing the selected tab removes exactly one custom tab",
        closed
            && mt_shell::window_background::tab_count(&window) == 1
            && after_close.labels == [name_two.as_str()]
            && after_close.selected == Some(0)
            && window.title().to_string() == name_two
            && removed_from_window
            && pane_two.resize_snapshot().drawable_pixels[0] > 1.0
            && pane_two.drawable_layer_frame_for_test()[2]
                == pane_two.resize_snapshot().bounds_points[0]
            && pane_two.drawable_layer_frame_for_test()[3]
                == pane_two.resize_snapshot().bounds_points[1]
            && pane_two.display_link_resident_for_test()
            && pane_two.display_link_paused_for_test() == Some(false)
            && pane_two.frame_counts().1 > survivor_ticks_before_close
            && closing_layer_ids
                .is_some_and(|ids| !ids.contains(&pane_two.drawable_layer_identity_for_test())),
        format!(
            "closed={closed}, count={}, header={after_close:?}, removed={}, survivor={:?}, survivor_layer={}, closing_layers={closing_layer_ids:?}",
            mt_shell::window_background::tab_count(&window),
            removed_from_window,
            pane_two.resize_snapshot().drawable_pixels,
            pane_two.drawable_layer_identity_for_test(),
        ),
    );

    let pane_three = make_pane(mtm, &ctx, frame);
    pane_two.split_right_for_probe();
    pump(0.1);
    let hidden_split = unsafe { pane_two.superview() }
        .and_then(|view| view.downcast::<NSSplitView>().ok())
        .expect("survivor tab split");
    hidden_split.setPosition_ofDividerAtIndex(180.0, 0);
    hidden_split.layoutSubtreeIfNeeded();
    let hidden_divider_before = hidden_split
        .subviews()
        .iter()
        .next()
        .expect("first hidden split pane")
        .frame()
        .size
        .width;
    assert!(mt_shell::window_background::append_tab(
        &window,
        &pane_three,
        mtm,
        &name_three,
    ));
    window.makeFirstResponder(Some(&pane_three));
    start_pane(&pane_three, &dir_three);
    pump_until(10.0, || pane_three.resize_snapshot().session_grid.is_some());
    pane_three.split_right_for_probe();
    pump(0.1);
    pane_three.equalize_splits_for_probe();
    pump(0.1);
    let hidden_divider_after = hidden_split
        .subviews()
        .iter()
        .next()
        .expect("first hidden split pane")
        .frame()
        .size
        .width;
    expect(
        "equalize in the selected tab cannot mutate a hidden tab's split tree",
        (hidden_divider_after - hidden_divider_before).abs() < 0.01,
        format!("hidden divider {hidden_divider_before}->{hidden_divider_after}"),
    );
    let session_grid_before_detach = pane_three.resize_snapshot().session_grid;
    let detached = mt_shell::app::detach_tab_for_probe(&window, 1);
    pump(0.3);
    let detached_ok = detached.as_ref().is_some_and(|destination| {
        mt_shell::window_background::tab_count(&window) == 1
            && mt_shell::window_background::tab_count(destination) == 1
            && window.tabGroup().is_none()
            && destination.tabGroup().is_none()
            && pane_two
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
            && pane_three
                .window()
                .is_some_and(|owner| owner.windowNumber() == destination.windowNumber())
            && pane_three.resize_snapshot().session_grid == session_grid_before_detach
            && pane_three.display_link_paused_for_test() == Some(false)
    });
    expect(
        "detaching moves the live tab into one independent NSWindow",
        detached_ok,
        detached.as_ref().map_or_else(
            || String::from("destination was not created"),
            |destination| {
                format!(
                    "source={} count={}, destination={} count={}, session {:?}->{:?}, paused={:?}",
                    window.windowNumber(),
                    mt_shell::window_background::tab_count(&window),
                    destination.windowNumber(),
                    mt_shell::window_background::tab_count(destination),
                    session_grid_before_detach,
                    pane_three.resize_snapshot().session_grid,
                    pane_three.display_link_paused_for_test(),
                )
            },
        ),
    );

    // Reattach the detached tab into the source window before the bulk-close check:
    // the transfer selects the moved session, preserves its live pane, and proves the
    // detach path is reversible inside one process.
    let detached_window = detached.as_ref().expect("detach destination");
    let detached_link_before =
        mt_shell::window_background::tab_deep_link_for_probe(detached_window, 0)
            .expect("detached deep link");
    let detached_pane_window_before = pane_three.window().map(|owner| owner.windowNumber());
    let reattached =
        mt_shell::window_background::transfer_tab_id_for_probe(detached_window, 0, &window, 1);
    pump(0.3);
    let reattached_header = mt_shell::window_background::tab_header_snapshot(&window);
    let reattached_ok = reattached
        && mt_shell::window_background::tab_count(&window) == 2
        && reattached_header.labels == [name_two.as_str(), name_three.as_str()]
        && reattached_header.selected == Some(1)
        && pane_three
            .window()
            .is_some_and(|owner| owner.windowNumber() == window.windowNumber())
        && pane_three.resize_snapshot().session_grid == session_grid_before_detach
        && pane_three.display_link_paused_for_test() == Some(false)
        && detached_pane_window_before != pane_three.window().map(|owner| owner.windowNumber());
    expect(
        "reattaching moves the live detached tab back without recreating its session",
        reattached_ok,
        format!(
            "reattached={reattached}, header={reattached_header:?}, session={:?}, paused={:?}",
            pane_three.resize_snapshot().session_grid,
            pane_three.display_link_paused_for_test(),
        ),
    );
    // A stale duplicate transfer to the now-closed detach source and a self-drop must
    // fail without touching the live source. Exercise insertion clamping against a
    // separate live destination so stale-target rejection and clamping are independent.
    // The deep link proves the moved identity survived the reattach verbatim.
    let moved_link_after =
        mt_shell::window_background::tab_deep_link_for_probe(&window, 1).expect("moved link");
    let stale_duplicate =
        mt_shell::window_background::transfer_tab_id_for_probe(detached_window, 0, &window, 0);
    let self_drop = mt_shell::window_background::transfer_tab_id_for_probe(&window, 1, &window, 0);
    let clamp_window = make_window(mtm);
    let clamp_pane = make_pane(mtm, &ctx, frame);
    mt_shell::window_background::install(&clamp_window, &clamp_pane, mtm);
    clamp_window.makeKeyAndOrderFront(None);
    let clamped =
        mt_shell::window_background::transfer_tab_id_for_probe(&window, 0, &clamp_window, 99);
    pump(0.2);
    expect(
        "stale, self and clamped transfers keep both windows intact",
        !stale_duplicate
            && !self_drop
            && clamped
            && moved_link_after == detached_link_before
            && mt_shell::window_background::tab_count(&window) == 1
            && mt_shell::window_background::tab_header_snapshot(&window).labels == [name_three]
            && mt_shell::window_background::tab_count(&clamp_window) == 2
            && pane_three
                .window()
                .is_some_and(|owner| owner.windowNumber() == window.windowNumber()),
        format!(
            "stale={stale_duplicate}, self={self_drop}, clamped={clamped}, header={:?}",
            mt_shell::window_background::tab_header_snapshot(&window),
        ),
    );
    // Restore the pre-existing two-tab shape the bulk-close check below assumes.
    assert!(mt_shell::window_background::transfer_tab_id_for_probe(
        &clamp_window,
        1,
        &window,
        0,
    ));
    pump(0.2);

    // Build a context Move item for the second tab, then deliberately change selection
    // before dispatch. The represented stable ID must win over the mutable selection.
    let context_move_label = mt_shell::window_background::tab_header_snapshot(&window)
        .labels
        .get(1)
        .cloned()
        .expect("second context-move label");
    clamp_window.miniaturize(None);
    pump(0.1);
    let context_destination_was_miniaturized = clamp_window.isMiniaturized();
    clamp_window.orderOut(None);
    let context_destination_was_hidden = !clamp_window.isVisible();
    assert!(
        mt_shell::window_background::perform_context_move_after_selection_for_probe(
            &window,
            1,
            0,
            clamp_window.windowNumber(),
        )
    );
    pump(0.2);
    let context_move_source = mt_shell::window_background::tab_header_snapshot(&window);
    let context_move_destination = mt_shell::window_background::tab_header_snapshot(&clamp_window);
    expect(
        "context Move keeps its captured stable tab across a selection change",
        context_move_source.count == 1
            && context_move_destination.labels.last() == Some(&context_move_label)
            && context_move_destination.selected == Some(context_move_destination.count - 1)
            && context_destination_was_hidden
            && clamp_window.isVisible()
            && (!context_destination_was_miniaturized || !clamp_window.isMiniaturized()),
        format!(
            "source={context_move_source:?}, destination={context_move_destination:?}, was_hidden={context_destination_was_hidden}, visible={}, was_mini={context_destination_was_miniaturized}, is_mini={}, destination_key={}",
            clamp_window.isVisible(),
            clamp_window.isMiniaturized(),
            clamp_window.isKeyWindow(),
        ),
    );
    assert!(mt_shell::window_background::transfer_tab_id_for_probe(
        &clamp_window,
        context_move_destination.count - 1,
        &window,
        1,
    ));
    pump(0.2);
    let pane_four = make_pane(mtm, &ctx, frame);
    let pane_five = make_pane(mtm, &ctx, frame);
    assert!(mt_shell::window_background::append_tab(
        &window, &pane_four, mtm, "four",
    ));
    assert!(mt_shell::window_background::append_tab(
        &window, &pane_five, mtm, "five",
    ));
    mt_shell::window_background::request_other_tabs_close_for_probe(&window);
    pump(0.1);
    expect(
        "Close Other Tabs removes all non-selected tabs in one controller transaction",
        mt_shell::window_background::tab_count(&window) == 1
            && pane_two.window().is_none()
            && pane_four.window().is_none()
            && pane_five.window().is_some()
            && mt_shell::window_background::tab_header_snapshot(&window).labels == ["five"],
        format!(
            "count={}, labels={:?}",
            mt_shell::window_background::tab_count(&window),
            mt_shell::window_background::tab_header_snapshot(&window).labels,
        ),
    );

    // A background shell can exit between physical drag events. The gesture must be
    // cancelled at that controller generation boundary; otherwise its old numeric source
    // index can suddenly name another stable tab and reorder or detach the wrong session.
    let drag_window = make_window(mtm);
    drag_window.setTitle(&NSString::from_str("drag-a"));
    let drag_frame = NSRect::new(NSPoint::ZERO, drag_window.contentLayoutRect().size);
    let drag_a = make_pane(mtm, &ctx, drag_frame);
    let drag_b = make_pane(mtm, &ctx, drag_frame);
    let drag_c = make_pane(mtm, &ctx, drag_frame);
    mt_shell::window_background::install(&drag_window, &drag_a, mtm);
    drag_window.makeFirstResponder(Some(&drag_a));
    drag_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &drag_window,
        &drag_b,
        mtm,
        "drag-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &drag_window,
        &drag_c,
        mtm,
        "drag-c",
    ));
    pump(0.25);
    assert!(mt_shell::window_background::set_tab_title_for_probe(
        &drag_window,
        1,
        "L",
    ));
    pump_until(1.0, || {
        mt_shell::window_background::tab_header_snapshot(&drag_window).labels[1] == "L"
    });
    let (native_preview, native_preview_caption) =
        mt_shell::window_background::native_tab_drag_preview_for_probe(&drag_window, 1)
            .expect("render native tab drag preview");
    let native_preview_size = native_preview.size();
    let native_preview_tiff = native_preview
        .TIFFRepresentation()
        .expect("encode native tab drag preview TIFF");
    let native_preview_bitmap =
        NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &native_preview_tiff)
            .expect("decode native tab drag preview bitmap");
    let native_preview_bytes = usize::try_from(native_preview_bitmap.bytesPerRow())
        .ok()
        .and_then(|row| {
            usize::try_from(native_preview_bitmap.pixelsHigh())
                .ok()
                .and_then(|height| row.checked_mul(height))
        })
        .unwrap_or(0);
    let native_preview_data = native_preview_bitmap.bitmapData();
    let native_preview_pixels = if native_preview_data.is_null() || native_preview_bytes == 0 {
        None
    } else {
        Some(unsafe {
            std::slice::from_raw_parts(native_preview_data.cast_const(), native_preview_bytes)
        })
    };
    let native_preview_nonempty =
        native_preview_pixels.is_some_and(|pixels| pixels.iter().any(|channel| *channel != 0));
    let preview_width = usize::try_from(native_preview_bitmap.pixelsWide()).unwrap_or(0);
    let preview_height = usize::try_from(native_preview_bitmap.pixelsHigh()).unwrap_or(0);
    let preview_row_bytes = usize::try_from(native_preview_bitmap.bytesPerRow()).unwrap_or(0);
    let preview_samples = usize::try_from(native_preview_bitmap.samplesPerPixel()).unwrap_or(0);
    let preview_pixel = |x: usize, y: usize| {
        let pixels = native_preview_pixels?;
        let start = y
            .checked_mul(preview_row_bytes)?
            .checked_add(x.checked_mul(preview_samples)?)?;
        let end = start.checked_add(preview_samples)?.min(pixels.len());
        (x < preview_width && y < preview_height && start < end).then_some(&pixels[start..end])
    };
    let far_body_pixel_nonempty = (|| {
        preview_pixel(
            preview_width.saturating_mul(3) / 4,
            preview_height.saturating_mul(3) / 4,
        )
        .map(|pixel| pixel.iter().any(|channel| *channel != 0))
    })()
    .unwrap_or(false);
    let transparent_corners = preview_pixel(0, 0)
        .is_some_and(|pixel| pixel.iter().all(|channel| *channel == 0))
        && preview_pixel(
            preview_width.saturating_sub(1),
            preview_height.saturating_sub(1),
        )
        .is_some_and(|pixel| pixel.iter().all(|channel| *channel == 0));

    // The test title is an asymmetric `L`. Find the full-width accent row, then require
    // the wider foot of the glyph to face that row. This catches a vertically mirrored
    // CoreText draw without baking one platform-specific antialiasing bitmap into the test.
    let scale_x = preview_width as f64 / native_preview_size.width;
    let scale_y = preview_height as f64 / native_preview_size.height;
    let caption_x0 = (native_preview_caption.origin.x * scale_x).round() as usize;
    let caption_x1 = ((native_preview_caption.origin.x + native_preview_caption.size.width)
        * scale_x)
        .round() as usize;
    let caption_y0 = (native_preview_caption.origin.y * scale_y).round() as usize;
    let caption_y1 = ((native_preview_caption.origin.y + native_preview_caption.size.height)
        * scale_y)
        .round() as usize;
    let background = preview_pixel(
        caption_x0 + (caption_x1.saturating_sub(caption_x0) / 10),
        caption_y0 + (caption_y1.saturating_sub(caption_y0) / 2),
    )
    .unwrap_or(&[]);
    let differs_from_background = |pixel: &[u8]| {
        pixel
            .iter()
            .zip(background)
            .take(3)
            .any(|(channel, base)| channel.abs_diff(*base) > 24)
    };
    let inner_x0 = caption_x0 + caption_x1.saturating_sub(caption_x0) / 4;
    let inner_x1 = caption_x1 - caption_x1.saturating_sub(caption_x0) / 4;
    let row_ink: Vec<usize> = (caption_y0..caption_y1)
        .map(|y| {
            (inner_x0..inner_x1)
                .filter(|x| preview_pixel(*x, y).is_some_and(differs_from_background))
                .count()
        })
        .collect();
    let accent_row = row_ink
        .iter()
        .enumerate()
        .max_by_key(|(_, count)| *count)
        .map_or(0, |(row, _)| row);
    let glyph_rows: Vec<(usize, usize)> = row_ink
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, count)| *count > 0 && *count < inner_x1.saturating_sub(inner_x0) / 2)
        .collect();
    let upright_l =
        glyph_rows
            .first()
            .zip(glyph_rows.last())
            .is_some_and(|((first_row, _), (last_row, _))| {
                let span = last_row.saturating_sub(*first_row) + 1;
                let third = (span / 3).max(1);
                let first_ink: usize = row_ink[*first_row..(*first_row + third).min(row_ink.len())]
                    .iter()
                    .sum();
                let last_start = (last_row + 1).saturating_sub(third);
                let last_ink: usize = row_ink[last_start..=(*last_row).min(row_ink.len() - 1)]
                    .iter()
                    .sum();
                if accent_row > (*first_row + *last_row) / 2 {
                    last_ink > first_ink
                } else {
                    first_ink > last_ink
                }
            });
    let drag_window_size = drag_window.frame().size;
    expect(
        "the shipped native drag renderer produces a bounded nonempty bitmap",
        native_preview_size.width > 0.0
            && native_preview_size.height > 0.0
            && native_preview_size.width < drag_window_size.width
            && native_preview_size.height < drag_window_size.height
            && native_preview_bitmap.pixelsWide() > 0
            && native_preview_bitmap.pixelsHigh() > 0
            && native_preview_nonempty
            && far_body_pixel_nonempty
            && transparent_corners
            && upright_l,
        format!(
            "points={native_preview_size:?}, pixels={}x{}, bytes={native_preview_bytes}, nonempty={native_preview_nonempty}, far_body={far_body_pixel_nonempty}, transparent_corners={transparent_corners}, upright_l={upright_l}, accent_row={accent_row}, glyph_rows={glyph_rows:?}",
            native_preview_bitmap.pixelsWide(),
            native_preview_bitmap.pixelsHigh(),
        ),
    );
    if let Some(path) = std::env::var_os("MT_TAB_DRAG_PREVIEW_PNG") {
        let properties = NSDictionary::new();
        let png = unsafe {
            native_preview_bitmap
                .representationUsingType_properties(NSBitmapImageFileType::PNG, &properties)
        }
        .expect("encode native tab drag preview PNG");
        assert!(png.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true,));
    }
    assert!(mt_shell::window_background::set_tab_title_for_probe(
        &drag_window,
        1,
        "drag-b",
    ));
    pump_until(1.0, || {
        mt_shell::window_background::tab_header_snapshot(&drag_window).labels[1] == "drag-b"
    });
    let point_a = mt_shell::window_background::tab_drag_point_for_probe(&drag_window, 0)
        .expect("drag tab A centre");
    let point_b = mt_shell::window_background::tab_drag_point_for_probe(&drag_window, 1)
        .expect("drag tab B centre");
    let drag_header_view = mt_shell::window_background::tab_header_view_for_probe(&drag_window)
        .expect("custom tab header");

    let down = mouse_event(&drag_window, NSEventType::LeftMouseDown, point_b, 9_991);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDown, &down);
    let below_threshold = NSPoint::new(point_b.x + 3.0, point_b.y);
    let dragged = mouse_event(
        &drag_window,
        NSEventType::LeftMouseDragged,
        below_threshold,
        9_992,
    );
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &dragged);
    let small_drag = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let up = mouse_event(
        &drag_window,
        NSEventType::LeftMouseUp,
        below_threshold,
        9_993,
    );
    send_mouse(&drag_header_view, NSEventType::LeftMouseUp, &up);
    expect(
        "a physical movement inside the four-point threshold remains a click, not a reorder",
        small_drag == Some((1, 1, false))
            && mt_shell::window_background::tab_header_snapshot(&drag_window).labels
                == ["drag-a", "drag-b", "drag-c"],
        format!("drag={small_drag:?}"),
    );

    let down = mouse_event(&drag_window, NSEventType::LeftMouseDown, point_b, 9_994);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDown, &down);
    let left = mouse_event(&drag_window, NSEventType::LeftMouseDragged, point_a, 9_995);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &left);
    let crossed_left = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let back = mouse_event(&drag_window, NSEventType::LeftMouseDragged, point_b, 9_996);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &back);
    let crossed_back = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let up = mouse_event(&drag_window, NSEventType::LeftMouseUp, point_b, 9_997);
    send_mouse(&drag_header_view, NSEventType::LeftMouseUp, &up);
    expect(
        "crossing and recrossing a neighbour midpoint reverses the live preview before drop",
        crossed_left == Some((1, 0, true))
            && crossed_back == Some((1, 1, true))
            && mt_shell::window_background::tab_header_snapshot(&drag_window).labels
                == ["drag-a", "drag-b", "drag-c"],
        format!("left={crossed_left:?}, back={crossed_back:?}"),
    );

    let down = mouse_event(&drag_window, NSEventType::LeftMouseDown, point_b, 10_001);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDown, &down);
    let dragged = mouse_event(&drag_window, NSEventType::LeftMouseDragged, point_a, 10_002);
    send_mouse(&drag_header_view, NSEventType::LeftMouseDragged, &dragged);
    let active_drag = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    mt_shell::window_background::request_surface_close_for_probe(&drag_a);
    let cancelled_drag = mt_shell::window_background::tab_drag_snapshot_for_probe(&drag_window);
    let up = mouse_event(&drag_window, NSEventType::LeftMouseUp, point_a, 10_003);
    send_mouse(&drag_header_view, NSEventType::LeftMouseUp, &up);
    let drag_header = mt_shell::window_background::tab_header_snapshot(&drag_window);
    expect(
        "an external tab removal cancels an in-flight mouse drag without identity transfer",
        active_drag == Some((1, 0, true))
            && cancelled_drag.is_none()
            && drag_a.window().is_none()
            && drag_b.window().is_some()
            && drag_c.window().is_some()
            && drag_header.labels == ["drag-b", "drag-c"],
        format!(
            "active={active_drag:?}, cancelled={cancelled_drag:?}, labels={:?}",
            drag_header.labels,
        ),
    );
    drag_window.close();

    let commit_drag_window = make_window(mtm);
    commit_drag_window.setTitle(&NSString::from_str("commit-a"));
    let commit_frame = NSRect::new(NSPoint::ZERO, commit_drag_window.contentLayoutRect().size);
    let commit_a = make_pane(mtm, &ctx, commit_frame);
    let commit_b = make_pane(mtm, &ctx, commit_frame);
    let commit_c = make_pane(mtm, &ctx, commit_frame);
    mt_shell::window_background::install(&commit_drag_window, &commit_a, mtm);
    assert!(mt_shell::window_background::append_tab(
        &commit_drag_window,
        &commit_b,
        mtm,
        "commit-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &commit_drag_window,
        &commit_c,
        mtm,
        "commit-c",
    ));
    commit_drag_window.makeKeyAndOrderFront(None);
    pump(0.25);
    let first = mt_shell::window_background::tab_drag_point_for_probe(&commit_drag_window, 0)
        .expect("first commit tab centre");
    let last = mt_shell::window_background::tab_drag_point_for_probe(&commit_drag_window, 2)
        .expect("last commit tab centre");
    let header_view = mt_shell::window_background::tab_header_view_for_probe(&commit_drag_window)
        .expect("commit custom tab header");
    let window_number = commit_drag_window.windowNumber();
    let down = mouse_event(
        &commit_drag_window,
        NSEventType::LeftMouseDown,
        first,
        10_011,
    );
    send_mouse(&header_view, NSEventType::LeftMouseDown, &down);
    let dragged = mouse_event(
        &commit_drag_window,
        NSEventType::LeftMouseDragged,
        last,
        10_012,
    );
    send_mouse(&header_view, NSEventType::LeftMouseDragged, &dragged);
    let preview = mt_shell::window_background::tab_drag_snapshot_for_probe(&commit_drag_window);
    let up = mouse_event(&commit_drag_window, NSEventType::LeftMouseUp, last, 10_013);
    send_mouse(&header_view, NSEventType::LeftMouseUp, &up);
    let committed = mt_shell::window_background::tab_header_snapshot(&commit_drag_window);
    expect(
        "dropping the first tab at the last midpoint commits one stable-ID reorder in one NSWindow",
        preview == Some((0, 2, true))
            && committed.labels == ["commit-b", "commit-c", "commit-a"]
            && committed.selected == Some(2)
            && commit_drag_window.windowNumber() == window_number
            && commit_drag_window.tabGroup().is_none(),
        format!("preview={preview:?}, header={committed:?}"),
    );
    commit_drag_window.close();

    // Overflow must remain useful at workstation-scale tab counts. The compact strip is
    // intentionally only the local, visual switcher: a lazy native menu provides the full
    // untruncated list, while title churn may update only the affected cached measurement.
    let overflow_window = make_window(mtm);
    overflow_window.setTitle(&NSString::from_str("overflow-0"));
    let overflow_frame = NSRect::new(NSPoint::ZERO, overflow_window.contentLayoutRect().size);
    let overflow_first = make_pane(mtm, &ctx, overflow_frame);
    mt_shell::window_background::install(&overflow_window, &overflow_first, mtm);
    overflow_window.makeFirstResponder(Some(&overflow_first));
    overflow_window.makeKeyAndOrderFront(None);
    let mut overflow_panes = vec![overflow_first];
    for index in 1..50 {
        let pane = make_pane(mtm, &ctx, overflow_frame);
        assert!(mt_shell::window_background::append_tab(
            &overflow_window,
            &pane,
            mtm,
            &format!("overflow-{index}"),
        ));
        overflow_panes.push(pane);
    }
    pump(0.25);
    let overflow_initial = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let header_view = mt_shell::window_background::tab_header_view_for_probe(&overflow_window)
        .expect("custom header view");
    for expected in 1..=4 {
        header_view.setNeedsDisplay(true);
        pump_until(0.5, || {
            mt_shell::window_background::tab_header_snapshot(&overflow_window).draw_calls
                >= overflow_initial.draw_calls + expected
        });
    }
    let after_forced_redraws = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let overflow_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&overflow_window);
    let overflow_menu_rows =
        mt_shell::window_background::all_tabs_menu_rows_for_probe(&overflow_window);
    let visible_tab_controls = overflow_ax[..50]
        .iter()
        .filter(|(_, hidden, _)| !hidden)
        .count();
    expect(
        "fifty tabs keep a bounded visible AX strip plus complete overflow navigation",
        overflow_initial.count == 50
            && overflow_initial.selected == Some(49)
            && overflow_ax.len() == 53
            && overflow_ax[..50]
                .iter()
                .enumerate()
                .all(|(index, (tag, _, focusable))| *tag == index as isize && *focusable)
            && visible_tab_controls > 0
            && visible_tab_controls < 50
            && overflow_ax[49] == (49, false, true)
            && overflow_ax[50..] == [(-1, false, true), (-3, false, true), (-2, false, true)]
            && overflow_menu_rows.len() == 50
            && overflow_menu_rows
                .iter()
                .filter(|(_, current)| *current)
                .count()
                == 1
            && overflow_menu_rows
                .iter()
                .any(|(title, _)| title.ends_with(" — hidden"))
            && overflow_menu_rows
                .iter()
                .any(|(title, _)| !title.ends_with(" — hidden"))
            && overflow_initial.title_run_builds == 50
            && after_forced_redraws.title_run_builds == overflow_initial.title_run_builds
            && after_forced_redraws.draw_calls >= overflow_initial.draw_calls + 4,
        format!(
            "header={overflow_initial:?}, after_redraws={after_forced_redraws:?}, visible_tabs={visible_tab_controls}, controls={overflow_ax:?}, menu_rows={overflow_menu_rows:?}"
        ),
    );
    let manual_offset = overflow_initial.max_scroll_milli as f64 / 3_000.0;
    assert!(mt_shell::window_background::scroll_tabs_for_probe(
        &overflow_window,
        manual_offset,
    ));
    let before_title = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    assert!(mt_shell::window_background::set_tab_title_for_probe(
        &overflow_window,
        0,
        "overflow-zero-with-a-much-longer-live-title",
    ));
    let after_title = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        "one background title update preserves the overflow viewport and remeasures one tab",
        overflow_initial.overflow
            && overflow_initial.title_measurements == overflow_initial.count as u64
            && before_title.scroll_offset_milli > 0
            && before_title.scroll_offset_milli < before_title.max_scroll_milli
            && before_title.viewport_anchor == after_title.viewport_anchor
            && before_title.title_run_builds == overflow_initial.title_run_builds
            && after_title.scroll_offset_milli == before_title.scroll_offset_milli
            && after_title.max_scroll_milli == before_title.max_scroll_milli
            && after_title.scroll_offset_milli > 0
            && after_title.scroll_offset_milli < after_title.max_scroll_milli
            && after_title.title_measurements == before_title.title_measurements + 1
            && after_title.title_run_builds == before_title.title_run_builds + 1,
        format!("before={before_title:?}, after={after_title:?}"),
    );

    let mut menu_landings = Vec::new();
    for index in [0, 25, 49] {
        assert!(
            mt_shell::window_background::perform_all_tabs_menu_item_for_probe(
                &overflow_window,
                index,
            )
        );
        let state = mt_shell::window_background::tab_header_snapshot(&overflow_window);
        let ax =
            mt_shell::window_background::accessibility_tab_controls_for_probe(&overflow_window);
        menu_landings.push((index, state.selected, ax[index].1));
    }
    expect(
        "the all-tabs menu reaches the first, middle, and last of fifty tabs and reveals each",
        menu_landings
            == [
                (0, Some(0), false),
                (25, Some(25), false),
                (49, Some(49), false),
            ],
        format!("landings={menu_landings:?}"),
    );

    assert!(
        mt_shell::window_background::perform_all_tabs_menu_item_for_probe(&overflow_window, 3,)
    );
    let menu_selected = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        "the all-tabs menu selects from the full untruncated overflow list",
        menu_selected.selected == Some(3)
            && menu_selected.labels.get(3).map(String::as_str) == Some("overflow-3"),
        format!("header={menu_selected:?}"),
    );

    assert!(
        mt_shell::window_background::perform_stale_all_tabs_menu_item_for_probe(
            &overflow_window,
            7,
            0,
        )
    );
    let stable_menu_selection = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        "an open all-tabs menu keeps stable tab identity across an unrelated close",
        stable_menu_selection.selected == Some(6)
            && stable_menu_selection.labels.get(6).map(String::as_str) == Some("overflow-7"),
        format!("header={stable_menu_selection:?}"),
    );

    let selected_before_stale_target = stable_menu_selection
        .selected
        .and_then(|index| stable_menu_selection.labels.get(index))
        .cloned();
    assert!(
        mt_shell::window_background::perform_stale_all_tabs_menu_item_for_probe(
            &overflow_window,
            4,
            4,
        )
    );
    let missing_menu_target = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let selected_after_stale_target = missing_menu_target
        .selected
        .and_then(|index| missing_menu_target.labels.get(index));
    expect(
        "a menu action for a tab closed while the menu was open cannot transfer to a neighbour",
        !missing_menu_target
            .labels
            .iter()
            .any(|label| label == "overflow-5")
            && selected_after_stale_target == selected_before_stale_target.as_ref(),
        format!(
            "before={selected_before_stale_target:?}, selected={selected_after_stale_target:?}, labels={:?}",
            missing_menu_target.labels,
        ),
    );

    assert!(mt_shell::window_background::select_tab(&overflow_window, 0));
    let at_start = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    assert!(mt_shell::window_background::scroll_tabs_for_probe(
        &overflow_window,
        at_start.max_scroll_milli as f64 / 1_000.0,
    ));
    assert!(mt_shell::window_background::select_tab(&overflow_window, 0));
    let reselected = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        "reselecting the current tab reveals it after manual overflow scrolling",
        reselected.selected == Some(0) && reselected.scroll_offset_milli == 0,
        format!("header={reselected:?}"),
    );

    // Reuse the already-large overflow fixture to exercise the restoration capacity
    // boundary without adding a second 64-renderer setup to this integration test.
    while mt_shell::window_background::tab_count(&overflow_window) < 63 {
        let index = mt_shell::window_background::tab_count(&overflow_window);
        let pane = make_pane(mtm, &ctx, overflow_frame);
        assert!(mt_shell::window_background::append_tab(
            &overflow_window,
            &pane,
            mtm,
            &format!("capacity-{index}"),
        ));
        overflow_panes.push(pane);
    }
    let transfer_source = make_window(mtm);
    let transfer_source_frame =
        NSRect::new(NSPoint::ZERO, transfer_source.contentLayoutRect().size);
    let transfer_source_first = make_pane(mtm, &ctx, transfer_source_frame);
    mt_shell::window_background::install(&transfer_source, &transfer_source_first, mtm);
    transfer_source.makeFirstResponder(Some(&transfer_source_first));
    transfer_source.makeKeyAndOrderFront(None);
    transfer_source_first.split_right_for_probe();
    pump_until(5.0, || {
        mt_shell::window_background::tab_pane_count_for_probe(&transfer_source) == 2
    });
    let source_link_before =
        mt_shell::window_background::tab_deep_link_for_probe(&transfer_source, 0)
            .expect("capacity source deep link");
    let destination_before = mt_shell::window_background::tab_header_snapshot(&overflow_window);
    let transfer_source_second = transfer_source
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .expect("new split pane is first responder");
    let source_panes_before = [transfer_source_first.clone(), transfer_source_second];
    let rejected = mt_shell::window_background::transfer_tab_id_for_probe(
        &transfer_source,
        0,
        &overflow_window,
        usize::MAX,
    );
    let destination_after_reject =
        mt_shell::window_background::tab_header_snapshot(&overflow_window);
    expect(
        "a split transfer that would exceed 64 panes rejects before extraction",
        !rejected
            && mt_shell::window_background::tab_count(&transfer_source) == 1
            && mt_shell::window_background::tab_deep_link_for_probe(&transfer_source, 0).as_deref()
                == Some(source_link_before.as_str())
            && destination_after_reject.count == destination_before.count
            && destination_after_reject.labels == destination_before.labels
            && destination_after_reject.selected == destination_before.selected
            && mt_shell::window_background::tab_pane_count_for_probe(&transfer_source) == 2
            && source_panes_before.iter().all(|pane| {
                pane.window()
                    .is_some_and(|owner| owner.windowNumber() == transfer_source.windowNumber())
            }),
        format!(
            "rejected={rejected}, source_link={:?}, destination_count={}, source_panes={}",
            mt_shell::window_background::tab_deep_link_for_probe(&transfer_source, 0),
            mt_shell::window_background::tab_count(&overflow_window),
            mt_shell::window_background::tab_pane_count_for_probe(&transfer_source),
        ),
    );

    // Free exactly one destination pane. The same moved split now lands on the exact
    // pane limit, after which visual, pointer/Command-T and native AX admission agree.
    assert!(mt_shell::window_background::close_tab_for_probe(
        &overflow_window,
        0,
    ));
    assert!(mt_shell::window_background::transfer_tab_id_for_probe(
        &transfer_source,
        0,
        &overflow_window,
        usize::MAX,
    ));
    pump(0.2);
    let at_capacity_count = mt_shell::window_background::tab_count(&overflow_window);
    let at_capacity_admission =
        mt_shell::window_background::new_tab_admission_for_probe(&overflow_window);
    let ax_attempt = mt_shell::window_background::perform_accessibility_tab_action_for_probe(
        &overflow_window,
        at_capacity_count,
    );
    let command_attempt = mt_shell::app::open_tab_for_probe(&overflow_window);
    expect(
        "an exact-limit transfer succeeds and disables New Tab visually and through AX",
        at_capacity_count == 63
            && mt_shell::window_background::tab_pane_count_for_probe(&overflow_window) == 64
            && at_capacity_admission == Some((false, Some(false)))
            && ax_attempt
            && !command_attempt
            && mt_shell::window_background::tab_count(&overflow_window) == at_capacity_count
            && source_panes_before.iter().all(|pane| {
                pane.window()
                    .is_some_and(|owner| owner.windowNumber() == overflow_window.windowNumber())
            }),
        format!(
            "tabs={at_capacity_count}, panes={}, admission={at_capacity_admission:?}, ax_attempt={ax_attempt}, command_attempt={command_attempt}",
            mt_shell::window_background::tab_pane_count_for_probe(&overflow_window),
        ),
    );
    overflow_window.close();

    // Incremental appends must initialize all geometry inputs, including the close-button
    // reserve. Equal labels therefore stay exactly equal before and after a forced full
    // metric rebuild, while the hot path still measures each new stable ID only once.
    let metric_window = make_window(mtm);
    metric_window.setTitle(&NSString::from_str("same-title"));
    let metric_frame = NSRect::new(NSPoint::ZERO, metric_window.contentLayoutRect().size);
    let metric_first = make_pane(mtm, &ctx, metric_frame);
    mt_shell::window_background::install(&metric_window, &metric_first, mtm);
    let mut metric_panes = vec![metric_first];
    for _ in 1..12 {
        let pane = make_pane(mtm, &ctx, metric_frame);
        assert!(mt_shell::window_background::append_tab(
            &metric_window,
            &pane,
            mtm,
            "same-title",
        ));
        metric_panes.push(pane);
    }
    let incremental_metrics = mt_shell::window_background::tab_header_snapshot(&metric_window);
    assert!(mt_shell::window_background::force_full_tab_metric_rebuild_for_probe(&metric_window,));
    let rebuilt_metrics = mt_shell::window_background::tab_header_snapshot(&metric_window);
    expect(
        "incremental tab metrics equal a full rebuild and reserve close space consistently",
        incremental_metrics.title_measurements == 12
            && incremental_metrics.tab_widths_milli.len() == 12
            && incremental_metrics
                .tab_widths_milli
                .windows(2)
                .all(|pair| pair[0] == pair[1])
            && incremental_metrics.tab_widths_milli == rebuilt_metrics.tab_widths_milli
            && rebuilt_metrics.title_measurements == incremental_metrics.title_measurements + 12,
        format!("incremental={incremental_metrics:?}, rebuilt={rebuilt_metrics:?}"),
    );
    metric_window.close();

    // The context item is validated from its captured stable ID each time AppKit updates
    // the menu. A single tab has nothing else to close; modal and stale targets must not
    // leave a destructive item enabled across a native menu-tracking boundary.
    let context_validation_window = make_window(mtm);
    let validation_frame = NSRect::new(
        NSPoint::ZERO,
        context_validation_window.contentLayoutRect().size,
    );
    let validation_a = make_pane(mtm, &ctx, validation_frame);
    mt_shell::window_background::install(&context_validation_window, &validation_a, mtm);
    context_validation_window.makeKeyAndOrderFront(None);
    expect(
        "Close Other Tabs is disabled when the captured tab is the only tab",
        mt_shell::window_background::context_close_others_enabled_for_probe(
            &context_validation_window,
            0,
            None,
        ) == Some(false),
        format!(
            "count={}, enabled={:?}",
            mt_shell::window_background::tab_count(&context_validation_window),
            mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            )
        ),
    );
    for label in ["validation-b", "validation-c"] {
        let pane = make_pane(mtm, &ctx, validation_frame);
        assert!(mt_shell::window_background::append_tab(
            &context_validation_window,
            &pane,
            mtm,
            label,
        ));
    }
    expect(
        "Close Other Tabs is enabled for a live captured tab with neighbours",
        mt_shell::window_background::context_close_others_enabled_for_probe(
            &context_validation_window,
            0,
            None,
        ) == Some(true),
        format!(
            "count={}, enabled={:?}",
            mt_shell::window_background::tab_count(&context_validation_window),
            mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            )
        ),
    );
    let validation_sheet = make_window(mtm);
    context_validation_window.beginSheet_completionHandler(&validation_sheet, None);
    pump_until(0.5, || context_validation_window.attachedSheet().is_some());
    expect(
        "Close Other Tabs is disabled while the window owns a modal sheet",
        context_validation_window.attachedSheet().is_some()
            && mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            ) == Some(false),
        format!(
            "sheet={}, enabled={:?}",
            context_validation_window.attachedSheet().is_some(),
            mt_shell::window_background::context_close_others_enabled_for_probe(
                &context_validation_window,
                0,
                None,
            )
        ),
    );
    context_validation_window.endSheet(&validation_sheet);
    pump_until(0.5, || context_validation_window.attachedSheet().is_none());
    validation_sheet.close();
    let stale_close_others = mt_shell::window_background::context_close_others_enabled_for_probe(
        &context_validation_window,
        0,
        Some(0),
    );
    expect(
        "Close Other Tabs disables a captured ID that vanished while two tabs survive",
        stale_close_others == Some(false)
            && mt_shell::window_background::tab_count(&context_validation_window) == 2,
        format!(
            "count={}, enabled={stale_close_others:?}",
            mt_shell::window_background::tab_count(&context_validation_window),
        ),
    );
    context_validation_window.close();

    // Context-menu actions cross AppKit menu/alert tracking. Every item therefore carries
    // the clicked stable ID instead of consulting whichever tab happens to be selected
    // after the modal boundary.
    let context_window = make_window(mtm);
    context_window.setTitle(&NSString::from_str("context-0"));
    let context_frame = NSRect::new(NSPoint::ZERO, context_window.contentLayoutRect().size);
    let context_first = make_pane(mtm, &ctx, context_frame);
    mt_shell::window_background::install(&context_window, &context_first, mtm);
    context_window.makeFirstResponder(Some(&context_first));
    context_window.makeKeyAndOrderFront(None);
    let mut context_panes = vec![context_first];
    for index in 1..4 {
        let pane = make_pane(mtm, &ctx, context_frame);
        assert!(mt_shell::window_background::append_tab(
            &context_window,
            &pane,
            mtm,
            &format!("context-{index}"),
        ));
        context_panes.push(pane);
    }
    assert!(
        mt_shell::window_background::rename_tab_after_selection_for_probe(
            &context_window,
            1,
            3,
            "captured-context-one",
        )
    );
    let context_renamed = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        "rename keeps the clicked stable tab identity across a selection change",
        context_renamed.selected == Some(3)
            && context_renamed.labels.get(1).map(String::as_str) == Some("captured-context-one")
            && context_renamed.labels.get(3).map(String::as_str) == Some("context-3"),
        format!("header={context_renamed:?}"),
    );
    assert!(
        mt_shell::window_background::perform_context_close_after_selection_for_probe(
            &context_window,
            1,
            3,
        )
    );
    let context_closed = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        "context Close Tab removes the clicked ID rather than the newly selected tab",
        !context_closed
            .labels
            .iter()
            .any(|label| label == "captured-context-one")
            && context_closed
                .labels
                .iter()
                .any(|label| label == "context-3")
            && context_closed
                .selected
                .and_then(|index| context_closed.labels.get(index))
                .map(String::as_str)
                == Some("context-3"),
        format!("header={context_closed:?}"),
    );
    assert!(
        mt_shell::window_background::perform_stale_context_close_for_probe(&context_window, 0,)
    );
    let stale_context = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        "stale context Close Tab is a no-op and cannot close the remaining neighbour window",
        stale_context.count == 2
            && !stale_context
                .labels
                .iter()
                .any(|label| label == "context-0")
            && context_window.isVisible(),
        format!(
            "visible={}, header={stale_context:?}",
            context_window.isVisible()
        ),
    );
    assert!(
        mt_shell::window_background::perform_context_close_others_after_selection_for_probe(
            &context_window,
            0,
            1,
        )
    );
    let context_others = mt_shell::window_background::tab_header_snapshot(&context_window);
    expect(
        "context Close Other Tabs preserves the clicked ID after selection changes",
        context_others.count == 1 && context_others.labels == ["context-2"],
        format!("header={context_others:?}"),
    );
    context_window.close();

    // This is the dangerous last-tab edge: capture A from a two-tab menu, close A by an
    // unrelated event, then deliver its stale action. B and its window must survive.
    let stale_last_window = make_window(mtm);
    stale_last_window.setTitle(&NSString::from_str("stale-a"));
    let stale_last_frame = NSRect::new(NSPoint::ZERO, stale_last_window.contentLayoutRect().size);
    let stale_last_a = make_pane(mtm, &ctx, stale_last_frame);
    let stale_last_b = make_pane(mtm, &ctx, stale_last_frame);
    mt_shell::window_background::install(&stale_last_window, &stale_last_a, mtm);
    stale_last_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &stale_last_window,
        &stale_last_b,
        mtm,
        "stale-b",
    ));
    assert!(
        mt_shell::window_background::perform_stale_context_close_for_probe(&stale_last_window, 0,)
    );
    let stale_last = mt_shell::window_background::tab_header_snapshot(&stale_last_window);
    expect(
        "a stale context action cannot close the last surviving neighbour",
        stale_last.count == 1 && stale_last.labels == ["stale-b"] && stale_last_window.isVisible(),
        format!(
            "visible={}, header={stale_last:?}",
            stale_last_window.isVisible()
        ),
    );
    stale_last_window.close();

    // Launch Services addresses a process-wide stable identity, never a mutable tab index
    // or window title. A valid link selects its exact tab and frontmost window; malformed
    // and stale links cannot transfer to a later neighbour.
    let link_window = make_window(mtm);
    link_window.setTitle(&NSString::from_str("link-a"));
    let link_frame = NSRect::new(NSPoint::ZERO, link_window.contentLayoutRect().size);
    let link_a = make_pane(mtm, &ctx, link_frame);
    let link_b = make_pane(mtm, &ctx, link_frame);
    let link_c = make_pane(mtm, &ctx, link_frame);
    mt_shell::window_background::install(&link_window, &link_a, mtm);
    link_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::window_background::append_tab(
        &link_window,
        &link_b,
        mtm,
        "link-b",
    ));
    assert!(mt_shell::window_background::append_tab(
        &link_window,
        &link_c,
        mtm,
        "link-c",
    ));
    let link_b_url = mt_shell::window_background::tab_deep_link_for_probe(&link_window, 1)
        .expect("live tab deep link");
    let link_a_url = mt_shell::window_background::tab_deep_link_for_probe(&link_window, 0)
        .expect("live tab deep link");
    let link_c_url = mt_shell::window_background::tab_deep_link_for_probe(&link_window, 2)
        .expect("live tab deep link");
    let decoy_window = make_window(mtm);
    decoy_window.setTitle(&NSString::from_str("link-decoy"));
    let decoy_pane = make_pane(mtm, &ctx, link_frame);
    mt_shell::window_background::install(&decoy_window, &decoy_pane, mtm);
    decoy_window.makeKeyAndOrderFront(None);
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    let linked = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        "a runtime deep link focuses the exact tab and its existing window",
        linked.selected == Some(1) && link_window.isVisible(),
        format!("visible={}, header={linked:?}", link_window.isVisible()),
    );
    assert!(mt_shell::window_background::reorder_tab_for_probe(
        &link_window,
        1,
        0,
    ));
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    let reordered_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        "a runtime deep link follows its stable identity across reorder",
        reordered_link.selected == Some(0)
            && reordered_link.labels.first().map(String::as_str) == Some("link-b"),
        format!("header={reordered_link:?}"),
    );
    // `NSApplication::hide` orders live windows offscreen. `isVisible` alone therefore
    // cannot distinguish that recoverable state from a retained window that has closed.
    // `orderOut` exercises the same window state without hiding or activating another app.
    link_window.orderOut(None);
    assert!(!link_window.isVisible());
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_a_url,
    ));
    let restored_hidden_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        "a runtime deep link restores an offscreen but still-live terminal window",
        link_window.isVisible()
            && restored_hidden_link.selected == Some(1)
            && restored_hidden_link.labels.get(1).map(String::as_str) == Some("link-a"),
        format!(
            "visible={}, header={restored_hidden_link:?}",
            link_window.isVisible()
        ),
    );
    let detached_link_window =
        mt_shell::app::detach_tab_for_probe(&link_window, 0).expect("detach linked tab");
    detached_link_window.miniaturize(None);
    assert!(mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    let detached_link = mt_shell::window_background::tab_header_snapshot(&detached_link_window);
    expect(
        "a runtime deep link follows a detached tab and restores its minimized window",
        detached_link.labels == ["link-b"]
            && detached_link.selected == Some(0)
            && !detached_link_window.isMiniaturized(),
        format!(
            "miniaturized={}, header={detached_link:?}",
            detached_link_window.isMiniaturized()
        ),
    );
    detached_link_window.close();
    pump(0.05);
    assert!(!mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_b_url,
    ));
    assert!(!mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        "metalterm://tab/not-a-valid-id",
    ));
    assert!(mt_shell::window_background::close_tab_for_probe(
        &link_window,
        0,
    ));
    assert!(!mt_shell::app::focus_tab_deep_link_for_probe(
        &app,
        &link_a_url,
    ));
    let after_stale_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        "a stale runtime deep link cannot select the surviving neighbour",
        after_stale_link.count == 1
            && after_stale_link.labels == ["link-c"]
            && after_stale_link.selected == Some(0),
        format!("header={after_stale_link:?}"),
    );
    let link_d = make_pane(mtm, &ctx, link_frame);
    assert!(mt_shell::window_background::append_tab(
        &link_window,
        &link_d,
        mtm,
        "link-d",
    ));
    assert!(mt_shell::app::deliver_open_urls_for_probe(
        &app,
        &[
            "https://example.invalid/not-metalterm",
            "metalterm://tab/not-a-valid-id",
            &link_b_url,
            &link_a_url,
            &link_c_url,
        ],
    ));
    let batch_link = mt_shell::window_background::tab_header_snapshot(&link_window);
    expect(
        "the Launch Services URL batch skips malformed and stale entries then selects the first live stable ID",
        batch_link.labels == ["link-c", "link-d"] && batch_link.selected == Some(0),
        format!("header={batch_link:?}"),
    );
    decoy_window.close();
    link_window.close();

    // The destination is deliberately a split tab whose remembered responder is its
    // second pane. Sleeping without pumping the main run loop after selection proves the
    // synchronous activation transaction restored that responder before reporting focus;
    // a later 20 Hz model pump cannot make a wrongly ordered transaction pass.
    let focus_window = make_window(mtm);
    focus_window.setTitle(&NSString::from_str("focus-a"));
    let focus_frame = NSRect::new(NSPoint::ZERO, focus_window.contentLayoutRect().size);
    let focus_a = make_pane(mtm, &ctx, focus_frame);
    let focus_b = make_pane(mtm, &ctx, focus_frame);
    mt_shell::window_background::install(&focus_window, &focus_a, mtm);
    focus_window.makeFirstResponder(Some(&focus_a));
    focus_window.makeKeyAndOrderFront(None);
    start_pane(&focus_a, &dir_one);
    assert!(mt_shell::window_background::append_tab(
        &focus_window,
        &focus_b,
        mtm,
        "focus-b",
    ));
    focus_window.makeFirstResponder(Some(&focus_b));
    start_pane(&focus_b, &dir_two);
    focus_b.split_right_for_probe();
    let mut focus_panes = Vec::new();
    pump_until(10.0, || {
        focus_panes.clear();
        if let Some(content) = focus_window.contentView() {
            collect_panes(&content, &mut focus_panes);
        }
        focus_panes.len() >= 3
            && focus_panes
                .iter()
                .all(|pane| pane.resize_snapshot().session_grid.is_some())
    });
    let focus_peer = focus_panes
        .iter()
        .find(|pane| !std::ptr::eq(&***pane, &*focus_a) && !std::ptr::eq(&***pane, &*focus_b))
        .cloned()
        .expect("second pane in focus destination tab");
    focus_window.makeFirstResponder(Some(&focus_peer));
    focus_peer.force_window_key_for_test();
    let split_focus_reports = dir_three.join("split-focus-reports.bin");
    insert_text(
        &focus_peer,
        &format!(
            "stty raw -echo; printf '\\033[?1004h'; dd bs=1 count=9 of={} 2>/dev/null; stty sane\n",
            shell_quote(&split_focus_reports),
        ),
    );
    pump_until(5.0, || {
        std::fs::metadata(&split_focus_reports).is_ok_and(|metadata| metadata.len() >= 3)
    });
    assert!(mt_shell::window_background::select_tab(&focus_window, 0));
    pump_until(5.0, || {
        std::fs::metadata(&split_focus_reports).is_ok_and(|metadata| metadata.len() >= 6)
    });
    assert!(mt_shell::window_background::select_tab(&focus_window, 1));
    let no_runloop_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < no_runloop_deadline
        && !std::fs::metadata(&split_focus_reports).is_ok_and(|metadata| metadata.len() >= 9)
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let split_focus_bytes = std::fs::read(&split_focus_reports).unwrap_or_default();
    let split_focus_responder = focus_window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok());
    expect(
        "a split tab restores its remembered pane before synchronous focus-in reporting",
        split_focus_bytes.as_slice() == b"\x1b[I\x1b[O\x1b[I"
            && split_focus_responder
                .as_ref()
                .is_some_and(|pane| std::ptr::eq(&**pane, &*focus_peer)),
        format!(
            "bytes={split_focus_bytes:?}, restored_peer={}",
            split_focus_responder
                .as_ref()
                .is_some_and(|pane| std::ptr::eq(&**pane, &*focus_peer)),
        ),
    );
    focus_window.close();

    // Exercise the exact asynchronous path used by the `+` button. The new custom tab must
    // be born with its inherited folder label and immutable stable-ID environment, rather
    // than briefly exposing the application name before the PTY reports its first title.
    let plus_dir = std::fs::canonicalize(scratch("plus-env")).expect("canonical plus dir");
    let plus_window = make_window(mtm);
    let plus_frame = NSRect::new(NSPoint::ZERO, plus_window.contentLayoutRect().size);
    let plus_parent = make_pane(mtm, &ctx, plus_frame);
    mt_shell::window_background::install(&plus_window, &plus_parent, mtm);
    plus_window.makeFirstResponder(Some(&plus_parent));
    plus_window.makeKeyAndOrderFront(None);
    plus_parent.start_clock_at(&plus_dir);
    plus_parent.start_display_link();
    pump_until(10.0, || {
        plus_parent.resize_snapshot().session_grid.is_some()
    });
    insert_text(
        &plus_parent,
        "printf '\\033]7;file://localhost%s\\007' \"$PWD\"\n",
    );
    pump_until(5.0, || plus_parent.session_cwd().is_some());
    assert_eq!(plus_parent.session_cwd().as_deref(), plus_dir.to_str());
    assert!(mt_shell::app::open_tab_for_probe(&plus_window));
    let immediate_plus_header = mt_shell::window_background::tab_header_snapshot(&plus_window);
    let plus_child = plus_window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .expect("new + tab first responder");
    let plus_tab_url = mt_shell::window_background::tab_deep_link_for_probe(&plus_window, 1)
        .expect("new + tab URL");
    let plus_name = plus_dir.file_name().unwrap().to_string_lossy();
    expect(
        "the + path creates the custom tab directly with its inherited folder label",
        immediate_plus_header.count == 2
            && immediate_plus_header.selected == Some(1)
            && immediate_plus_header.labels.get(1).map(String::as_str) == Some(plus_name.as_ref())
            && immediate_plus_header
                .labels
                .iter()
                .all(|label| label != "Metalterm")
            && !std::ptr::eq(&*plus_child, &*plus_parent),
        format!("header={immediate_plus_header:?}"),
    );
    // Open again before the first child has produced OSC 7. The pending pane must expose
    // its inherited seed immediately; otherwise a burst of Command-T falls back to Home.
    assert!(mt_shell::app::open_tab_for_probe(&plus_window));
    let plus_burst_header = mt_shell::window_background::tab_header_snapshot(&plus_window);
    let plus_grandchild = plus_window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .expect("second burst + tab first responder");
    let plus_burst_url = mt_shell::window_background::tab_deep_link_for_probe(&plus_window, 2)
        .expect("second burst + tab URL");
    expect(
        "a burst Command-T inherits the pending predecessor's CWD without waiting for OSC 7",
        plus_burst_header.count == 3
            && plus_burst_header.selected == Some(2)
            && plus_burst_header.labels.get(2).map(String::as_str) == Some(plus_name.as_ref())
            && !std::ptr::eq(&*plus_grandchild, &*plus_child),
        format!("header={plus_burst_header:?}"),
    );
    pump_until(10.0, || {
        !plus_child.has_pending_initial_session_for_probe()
            && plus_child.resize_snapshot().session_grid.is_some()
            && !plus_grandchild.has_pending_initial_session_for_probe()
            && plus_grandchild.resize_snapshot().session_grid.is_some()
    });
    let plus_env_report = plus_dir.join("plus-env.txt");
    insert_text(
        &plus_child,
        &format!(
            "printf '%s|%s\\n' \"$PWD\" \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&plus_env_report),
        ),
    );
    pump_until(5.0, || plus_env_report.exists());
    let plus_env = std::fs::read_to_string(&plus_env_report).unwrap_or_default();
    expect(
        "the async + child inherits CWD and its own stable runtime tab URL atomically",
        plus_env.trim() == format!("{}|{plus_tab_url}", plus_dir.display()),
        format!(
            "child={:?}, expected={}|{plus_tab_url}",
            plus_env.trim(),
            plus_dir.display(),
        ),
    );
    let plus_burst_report = plus_dir.join("plus-burst-env.txt");
    insert_text(
        &plus_grandchild,
        &format!(
            "printf '%s|%s\\n' \"$PWD\" \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&plus_burst_report),
        ),
    );
    pump_until(5.0, || plus_burst_report.exists());
    let plus_burst_env = std::fs::read_to_string(&plus_burst_report).unwrap_or_default();
    expect(
        "the second asynchronous burst tab preserves both CWD and its own stable URL",
        plus_burst_env.trim() == format!("{}|{plus_burst_url}", plus_dir.display()),
        format!(
            "child={:?}, expected={}|{plus_burst_url}",
            plus_burst_env.trim(),
            plus_dir.display(),
        ),
    );
    plus_window.close();

    // Exercise the public synchronous exact-directory entry point end to end. A lower-level
    // PTY test pins environment scrubbing; this proves TerminalView resolves its owning
    // custom TabId before handing both immutable spawn inputs through Renderer and Session.
    let env_dir = std::fs::canonicalize(scratch("exact-env")).expect("canonical env dir");
    let env_window = make_window(mtm);
    let env_frame = NSRect::new(NSPoint::ZERO, env_window.contentLayoutRect().size);
    let env_pane = make_pane(mtm, &ctx, env_frame);
    mt_shell::window_background::install(&env_window, &env_pane, mtm);
    env_window.makeFirstResponder(Some(&env_pane));
    env_window.makeKeyAndOrderFront(None);
    let env_tab_url = mt_shell::window_background::tab_deep_link_for_probe(&env_window, 0)
        .expect("exact-cwd tab URL");
    env_pane.start_clock_at(&env_dir);
    env_pane.start_display_link();
    pump_until(10.0, || env_pane.resize_snapshot().session_grid.is_some());
    let exact_env_report = env_dir.join("exact-env.txt");
    insert_text(
        &env_pane,
        &format!(
            "printf '%s|%s\\n' \"$PWD\" \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&exact_env_report),
        ),
    );
    pump_until(5.0, || exact_env_report.exists());
    let exact_env = std::fs::read_to_string(&exact_env_report).unwrap_or_default();
    expect(
        "exact-CWD TerminalView spawn gives the child its owning runtime tab URL",
        exact_env.trim() == format!("{}|{env_tab_url}", env_dir.display()),
        format!(
            "child={:?}, expected={}|{env_tab_url}",
            exact_env.trim(),
            env_dir.display()
        ),
    );

    env_pane.split_right_for_probe();
    let mut env_panes = Vec::new();
    pump_until(10.0, || {
        env_panes.clear();
        if let Some(content) = env_window.contentView() {
            collect_panes(&content, &mut env_panes);
        }
        env_panes.len() == 2
            && env_panes
                .iter()
                .all(|pane| pane.resize_snapshot().session_grid.is_some())
    });
    let env_peer = env_panes
        .iter()
        .find(|pane| !std::ptr::eq(&***pane, &*env_pane))
        .cloned()
        .expect("split child in exact-CWD tab");
    let split_env_report = env_dir.join("split-env.txt");
    insert_text(
        &env_peer,
        &format!(
            "printf '%s\\n' \"$METALTERM_TAB_URL\" > {}\n",
            shell_quote(&split_env_report),
        ),
    );
    pump_until(5.0, || split_env_report.exists());
    let split_env = std::fs::read_to_string(&split_env_report).unwrap_or_default();
    expect(
        "every split child inherits the same owning runtime tab URL",
        split_env.trim() == env_tab_url,
        format!("child={:?}, expected={env_tab_url}", split_env.trim()),
    );
    env_window.close();

    // Keep this per-window command regression last: toggling header visibility schedules
    // AppKit display work, while the earlier assertions intentionally measure exact
    // display-link ownership and must not inherit unrelated queued paints.
    let forced_window = make_window(mtm);
    forced_window.setTitle(&NSString::from_str("single-forced"));
    let forced_frame = NSRect::new(NSPoint::ZERO, forced_window.contentLayoutRect().size);
    let forced_pane = make_pane(mtm, &ctx, forced_frame);
    mt_shell::window_background::install(&forced_window, &forced_pane, mtm);
    forced_window.makeKeyAndOrderFront(None);
    let forced_bounds = forced_pane.bounds();
    let forced_compact_geometry = header_geometry(&forced_window, &forced_pane);
    assert!(mt_shell::window_background::toggle_single_tab_visibility_for_probe(&forced_window));
    let forced_visible = mt_shell::window_background::tab_header_snapshot(&forced_window);
    let forced_expanded_geometry = header_geometry(&forced_window, &forced_pane);
    let forced_ax =
        mt_shell::window_background::accessibility_tab_controls_for_probe(&forced_window);
    assert!(mt_shell::window_background::toggle_single_tab_visibility_for_probe(&forced_window));
    let forced_hidden = mt_shell::window_background::tab_header_snapshot(&forced_window);
    let forced_hidden_bounds = forced_pane.bounds();
    let forced_second = make_pane(mtm, &ctx, forced_frame);
    assert!(mt_shell::window_background::append_tab(
        &forced_window,
        &forced_second,
        mtm,
        "forced-second",
    ));
    let required_before = mt_shell::window_background::tab_header_snapshot(&forced_window);
    let required_toggle =
        mt_shell::window_background::toggle_single_tab_visibility_for_probe(&forced_window);
    let required_after = mt_shell::window_background::tab_header_snapshot(&forced_window);
    expect(
        "Window Tab Bar expands only an optional single-tab strip while preserving the outer window and controls",
        forced_visible.tab_widths_milli == [180_000]
            && forced_visible.plus_rect_milli.2 == 34_000
            && forced_ax
                == [
                    (0, false, true),
                    (-1, false, true),
                    (-3, true, true),
                    (-2, false, true),
                ]
            && forced_hidden.tab_widths_milli.is_empty()
            && !required_toggle
            && required_before.count == 2
            && required_after.count == 2
            && !required_after.tab_widths_milli.is_empty()
            && forced_hidden_bounds == forced_bounds
            && header_partition_matches(&forced_window, &forced_expanded_geometry, true, 1.0)
            && fixed_header_controls(&forced_compact_geometry, &forced_expanded_geometry),
        format!(
            "visible={forced_visible:?}/{forced_ax:?}, hidden={forced_hidden:?}, required={required_before:?}->{required_after:?} ({required_toggle}), bounds={forced_bounds:?}->{forced_hidden_bounds:?}",
        ),
    );
    forced_window.close();

    if let Some(detached) = detached.as_ref() {
        detached.close();
    }
    window.close();
    pump(0.1);

    let move_source = make_window(mtm);
    let move_source_frame = NSRect::new(NSPoint::ZERO, move_source.contentLayoutRect().size);
    let move_source_pane = make_pane(mtm, &ctx, move_source_frame);
    mt_shell::window_background::install(&move_source, &move_source_pane, mtm);
    move_source.makeKeyAndOrderFront(None);
    let native_minimize_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("Minimize"),
            Some(objc2::sel!(performMiniaturize:)),
            &NSString::from_str(""),
        )
    };
    let native_minimize_enabled: objc2::runtime::Bool =
        unsafe { objc2::msg_send![&*move_source, validateMenuItem: &*native_minimize_item] };
    // Earlier fixture windows can remain retained after their local assertions. Close every
    // other terminal now so this is a real no-destination guard, not an assumption about
    // fixture teardown order.
    for candidate in NSApplication::sharedApplication(mtm).windows() {
        if !std::ptr::eq(&*candidate, &*move_source)
            && mt_shell::window_background::tab_count(&candidate) > 0
        {
            candidate.close();
        }
    }
    pump(0.1);
    let move_available_without_destination =
        mt_shell::tabmenu::has_move_tab_destination_for_probe(mtm, &move_source);
    let move_destination = make_window(mtm);
    let move_destination_frame =
        NSRect::new(NSPoint::ZERO, move_destination.contentLayoutRect().size);
    let move_destination_pane = make_pane(mtm, &ctx, move_destination_frame);
    mt_shell::window_background::install(&move_destination, &move_destination_pane, mtm);
    let compatible_move_destination =
        mt_shell::tabmenu::has_move_tab_destination_for_probe(mtm, &move_source);
    expect(
        "Move Tab enables only with a compatible destination and native window validation survives",
        !native_minimize_enabled.as_bool()
            && !move_available_without_destination
            && compatible_move_destination,
        format!(
            "native_minimize={}, no_destination={}, compatible_destination={compatible_move_destination}",
            native_minimize_enabled.as_bool(),
            !move_available_without_destination,
        ),
    );
    move_destination.close();
    move_source.close();

    expect(
        "custom-tab lifecycle raises nothing at the Objective-C boundary",
        guard_failures() == 0,
        format!("{} guard failures", guard_failures()),
    );

    let _ = std::fs::remove_dir_all(&dir_one);
    let _ = std::fs::remove_dir_all(&dir_two);
    let _ = std::fs::remove_dir_all(&dir_three);
    let _ = std::fs::remove_dir_all(&plus_dir);
    let _ = std::fs::remove_dir_all(&env_dir);

    if !problems.is_empty() {
        eprintln!("\ntab title: {} failed", problems.len());
        for problem in problems {
            eprintln!("  - {problem}");
        }
        std::process::exit(1);
    }
    println!("\ntab title: custom single-window lifecycle passed");
}
