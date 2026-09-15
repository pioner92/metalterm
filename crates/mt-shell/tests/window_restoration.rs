//! Main-thread AppKit coverage for terminal-window restoration identity and the off path.
//!
//! `harness = false` keeps AppKit on the process main thread. Every window is parked far
//! offscreen under a prohibited activation policy, so the probe cannot take focus.

#[cfg(debug_assertions)]
use std::cell::Cell;
#[cfg(debug_assertions)]
use std::rc::Rc;

#[cfg(debug_assertions)]
use block2::RcBlock;
#[cfg(debug_assertions)]
use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
#[cfg(debug_assertions)]
use mt_shell::{TerminalView, split::PaneSplitView};
#[cfg(debug_assertions)]
use objc2::rc::Retained;
#[cfg(debug_assertions)]
use objc2::runtime::{AnyClass, AnyObject};
#[cfg(debug_assertions)]
use objc2::{AnyThread, ClassType, Message, ProtocolType};
#[cfg(debug_assertions)]
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSSplitView, NSUserInterfaceItemIdentification, NSView, NSWindow, NSWindowOrderingMode,
    NSWindowRestoration, NSWindowStyleMask, NSWindowTabbingMode,
};
#[cfg(debug_assertions)]
use objc2_foundation::{
    MainThreadMarker, NSData, NSDecodingFailurePolicy, NSError, NSKeyedArchiver, NSKeyedUnarchiver,
    NSPoint, NSRect, NSSize, NSString, NSUUID,
};

#[cfg(debug_assertions)]
fn window(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
        mtm,
        NSRect::new(
            NSPoint::new(-14_000.0, -14_000.0),
            NSSize::new(800.0, 500.0),
        ),
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable,
    ));
    window.setTabbingMode(NSWindowTabbingMode::Preferred);
    window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

#[cfg(debug_assertions)]
fn terminal(
    mtm: MainThreadMarker,
    frame: NSRect,
    context: &Rc<GpuContext>,
) -> Retained<TerminalView> {
    let renderer = Renderer::new(Rc::clone(context), 2.0).expect("test renderer");
    TerminalView::new(mtm, frame, renderer)
}

#[cfg(debug_assertions)]
fn collect_layout(
    view: &NSView,
    panes: &mut Vec<Retained<TerminalView>>,
    splits: &mut Vec<Retained<NSSplitView>>,
) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        panes.push(pane.retain());
        return;
    }
    if let Some(split) = view.downcast_ref::<NSSplitView>() {
        splits.push(split.retain());
    }
    for child in view.subviews().iter() {
        collect_layout(&child, panes, splits);
    }
}

#[cfg(debug_assertions)]
fn ratio(split: &NSSplitView) -> f64 {
    let children = split.subviews();
    let mut children = children.iter();
    let first = children.next().expect("first split child").frame().size;
    let second = children.next().expect("second split child").frame().size;
    let (first, second) = if split.isVertical() {
        (first.width, second.width)
    } else {
        (first.height, second.height)
    };
    first / (first + second)
}

#[cfg(debug_assertions)]
const COMPACT_HEADER_LOGICAL_HEIGHT: f64 = 33.6;
#[cfg(debug_assertions)]
const EXPANDED_HEADER_LOGICAL_HEIGHT: f64 = 45.0;

#[cfg(debug_assertions)]
fn assert_header_partition(window: &NSWindow, base_height: f64, label: &str) {
    let content = window.contentView().expect("window content view");
    let header = mt_shell::window_background::tab_header_view_for_probe(window)
        .expect("window-owned tab header");
    let pane = mt_shell::window_background::pane_root(window).expect("selected pane root");
    let bounds = content.bounds();
    let header_frame = header.frame();
    let pane_frame = pane.frame();
    let zoom = mt_gpu::settings_store::shared()
        .borrow()
        .get(mt_core::Field::UiZoom)
        .as_float()
        .unwrap_or(1.0);
    let backing_scale = window.backingScaleFactor().max(1.0);
    let expected_height = (base_height * zoom * backing_scale).round() / backing_scale;
    let epsilon = 0.000_1;
    let near = |actual: f64, expected: f64| (actual - expected).abs() <= epsilon;

    assert!(
        near(header_frame.size.height, expected_height)
            && near(header_frame.origin.x, bounds.origin.x)
            && near(header_frame.size.width, bounds.size.width)
            && near(pane_frame.origin.x, bounds.origin.x)
            && near(pane_frame.origin.y, bounds.origin.y)
            && near(pane_frame.size.width, bounds.size.width)
            && near(
                pane_frame.origin.y + pane_frame.size.height,
                header_frame.origin.y
            )
            && near(
                header_frame.origin.y + header_frame.size.height,
                bounds.origin.y + bounds.size.height
            ),
        "{label}: header/pane must partition the captured content bounds without a gap or overlap; \
         header={header_frame:?}, pane={pane_frame:?}, bounds={bounds:?}, zoom={zoom}, \
         backing_scale={backing_scale}, expected_height={expected_height}"
    );
}

#[cfg(debug_assertions)]
fn mouse_event(event_type: NSEventType, window: &NSWindow, location: NSPoint) -> Retained<NSEvent> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        event_type,
        location,
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        0.0,
    )
    .expect("synthetic divider event")
}

#[cfg(debug_assertions)]
fn decoder_from(encoder: &NSKeyedArchiver) -> Retained<NSKeyedUnarchiver> {
    let archive = encoder.encodedData();
    unsafe { NSKeyedUnarchiver::initForReadingFromData_error(NSKeyedUnarchiver::alloc(), &archive) }
        .expect("decode test archive")
}

#[cfg(debug_assertions)]
fn restore_window(
    app: &NSApplication,
    restoration_class: &AnyClass,
    decoder: &NSKeyedUnarchiver,
    identifier: &str,
) -> Option<Retained<NSWindow>> {
    let restored_pointer = Rc::new(Cell::new(std::ptr::null_mut::<NSWindow>()));
    let callback_pointer = Rc::clone(&restored_pointer);
    let completion = RcBlock::new(move |restored: *mut NSWindow, error: *mut NSError| {
        assert!(error.is_null(), "restoration returned an error");
        callback_pointer.set(restored);
    });
    let identifier = NSString::from_str(identifier);
    let previous = mt_shell::app::set_window_restoration_enabled_for_probe(true);
    let _: () = unsafe {
        objc2::msg_send![
            restoration_class,
            restoreWindowWithIdentifier: &*identifier,
            state: decoder,
            completionHandler: &*completion
        ]
    };
    mt_shell::app::set_window_restoration_enabled_for_probe(previous);
    let pointer = restored_pointer.get();
    (!pointer.is_null()).then(|| {
        app.windows()
            .iter()
            .find(|window| std::ptr::eq(&**window, pointer))
            .expect("restored window is registered with NSApp")
            .retain()
    })
}

#[cfg(debug_assertions)]
fn assert_single_pane_fallback(window: &NSWindow) -> Option<Retained<TerminalView>> {
    let root = mt_shell::window_background::pane_root(window)?;
    let mut panes = Vec::new();
    let mut splits = Vec::new();
    collect_layout(&root, &mut panes, &mut splits);
    let pane = panes.first()?.clone();
    let focused = window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .is_some_and(|responder| std::ptr::eq(&*responder, &*pane));
    (panes.len() == 1 && splits.is_empty() && focused).then_some(pane)
}

#[cfg(debug_assertions)]
fn replay_archive_in_fresh_process(path: &str) -> bool {
    let mtm = MainThreadMarker::new().expect("replay child main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let archive = NSData::with_bytes(&bytes);
    let Ok(decoder) = (unsafe {
        NSKeyedUnarchiver::initForReadingFromData_error(NSKeyedUnarchiver::alloc(), &archive)
    }) else {
        return false;
    };
    let seed = window(mtm);
    mt_shell::app::configure_window_restoration_for_probe(&seed, mtm, true);
    let Some(restoration_class) = (unsafe { seed.restorationClass() }) else {
        return false;
    };
    let Some(restored) = restore_window(&app, restoration_class, &decoder, "metalterm-terminal-38")
    else {
        return false;
    };
    let Some(root) = mt_shell::window_background::pane_root(&restored) else {
        return false;
    };
    let mut panes = Vec::new();
    let mut splits = Vec::new();
    collect_layout(&root, &mut panes, &mut splits);
    let marker = panes.iter().any(|pane| {
        pane.restoration_surface_active_for_probe()
            && pane
                .restoration_surface_text_for_probe()
                .contains("live restoration marker")
    });
    let ok = !restored.isVisible()
        && panes.len() == 3
        && splits.len() == 2
        && splits[0].isVertical()
        && !splits[1].isVertical()
        && marker;
    mt_shell::app::configure_window_restoration_for_probe(&restored, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&seed, mtm, false);
    restored.close();
    seed.close();
    ok
}

#[cfg(debug_assertions)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("window_restoration: test");
        }
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--replay-archive") {
        let ok = args
            .get(index + 1)
            .is_some_and(|path| replay_archive_in_fresh_process(path));
        std::process::exit(i32::from(!ok));
    }

    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    mt_shell::settings_ui::write_always_show_tabs_for_probe(false);
    let mut failures = Vec::new();
    let mut expect = |name: &str, ok: bool, detail: String| {
        println!("{} {name}: {detail}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures.push(format!("{name}: {detail}"));
        }
    };

    let off = window(mtm);
    mt_shell::app::configure_window_restoration_for_probe(&off, mtm, false);
    expect(
        "off is explicitly non-restorable",
        !off.isRestorable() && off.identifier().is_none(),
        format!(
            "restorable {}, identifier {:?}",
            off.isRestorable(),
            off.identifier().map(|identifier| identifier.to_string())
        ),
    );
    expect(
        "off clears the restoration class",
        unsafe { off.restorationClass() }.is_none(),
        format!("class present {}", unsafe {
            off.restorationClass().is_some()
        }),
    );

    let first = window(mtm);
    let second = window(mtm);
    mt_shell::app::configure_window_restoration_for_probe(&first, mtm, true);
    mt_shell::app::configure_window_restoration_for_probe(&second, mtm, true);
    let first_id = first.identifier().map(|identifier| identifier.to_string());
    let second_id = second.identifier().map(|identifier| identifier.to_string());
    let first_frame = first.frameAutosaveName().to_string();
    let second_frame = second.frameAutosaveName().to_string();
    let restoration_protocol =
        <dyn NSWindowRestoration>::protocol().expect("NSWindowRestoration protocol");
    let classes_conform = [unsafe { first.restorationClass() }, unsafe {
        second.restorationClass()
    }]
    .into_iter()
    .all(|class| class.is_some_and(|class| class.conforms_to(restoration_protocol)));
    expect(
        "enabled terminals have unique restoration identities",
        first.isRestorable()
            && second.isRestorable()
            && first_id
                .as_deref()
                .is_some_and(|id| id.starts_with("metalterm-terminal-"))
            && second_id
                .as_deref()
                .is_some_and(|id| id.starts_with("metalterm-terminal-"))
            && first_id != second_id
            && first_id.as_deref() == Some(first_frame.as_str())
            && second_id.as_deref() == Some(second_frame.as_str()),
        format!(
            "identifiers {first_id:?}/{second_id:?}, frame names {first_frame:?}/{second_frame:?}"
        ),
    );
    expect(
        "the assigned class explicitly conforms to NSWindowRestoration",
        classes_conform,
        format!("both classes conform {classes_conform}"),
    );

    // Restored native tabs carry opt-in-only frame names. On opt-out those names disappear
    // and exactly the selected representative inherits the old frame mechanism; giving
    // both tabs a default frame slot makes them overwrite one another on every group move.
    first.addTabbedWindow_ordered(&second, NSWindowOrderingMode::Above);
    second.makeKeyAndOrderFront(None);
    mt_shell::app::preserve_frame_for_restoration_probe(&first, mtm);
    mt_shell::app::preserve_frame_for_restoration_probe(&second, mtm);
    let named = [&first, &second]
        .into_iter()
        .filter(|window| window.frameAutosaveName().length() != 0)
        .count();
    expect(
        "opting out preserves one frame per native tab group",
        named == 1
            && [&first, &second].into_iter().all(|window| {
                !window
                    .frameAutosaveName()
                    .to_string()
                    .starts_with("metalterm-terminal-")
            }),
        format!("{named} non-restoration frame autosave names (want 1)"),
    );
    mt_shell::app::configure_window_restoration_for_probe(&first, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&second, mtm, false);
    expect(
        "the opt-out clears every tab's AppKit restoration identity",
        !first.isRestorable()
            && !second.isRestorable()
            && first.identifier().is_none()
            && second.identifier().is_none(),
        format!(
            "restorable {}/{}, identifiers {first_id:?}/{second_id:?}",
            first.isRestorable(),
            second.isRestorable()
        ),
    );

    // An ordinary window already owns the exact frame-autosave mechanism the default-off
    // app has always used. Toggling restoration on and back off must keep that name and
    // must not give a second default slot to a tab merely because it is selected.
    let historical = window(mtm);
    let added_tab = window(mtm);
    let historical_name = NSString::from_str("metalterm-window-restoration-probe");
    let historical_named = historical.setFrameAutosaveName(&historical_name);
    mt_shell::app::configure_window_restoration_for_probe(&historical, mtm, true);
    mt_shell::app::configure_window_restoration_for_probe(&added_tab, mtm, true);
    historical.addTabbedWindow_ordered(&added_tab, NSWindowOrderingMode::Above);
    added_tab.makeKeyAndOrderFront(None);
    mt_shell::app::preserve_frame_for_restoration_probe(&historical, mtm);
    mt_shell::app::preserve_frame_for_restoration_probe(&added_tab, mtm);
    expect(
        "an on/off round trip preserves the default frame owner",
        historical_named
            && historical.frameAutosaveName() == historical_name
            && added_tab.frameAutosaveName().length() == 0,
        format!(
            "historical {:?}, added tab {:?}",
            historical.frameAutosaveName().to_string(),
            added_tab.frameAutosaveName().to_string()
        ),
    );
    mt_shell::app::configure_window_restoration_for_probe(&historical, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&added_tab, mtm, false);

    // Encode through the real NSWindowDelegate callback, restore through the real
    // NSWindowRestoration class callback, then inspect the rebuilt AppKit hierarchy.
    let frame = NSRect::new(
        NSPoint::new(-14_000.0, -14_000.0),
        NSSize::new(900.0, 600.0),
    );
    let context = GpuContext::new(DRAWABLE_FORMAT).expect("Metal context");
    let source = window(mtm);
    let left = terminal(mtm, frame, &context);
    let top = terminal(mtm, frame, &context);
    let bottom = terminal(mtm, frame, &context);
    let inner = PaneSplitView::new(mtm, frame, false);
    inner.addSubview(&top);
    inner.addSubview(&bottom);
    inner.adjustSubviews();
    let root = PaneSplitView::new(mtm, frame, true);
    root.addSubview(&left);
    root.addSubview(&inner);
    root.adjustSubviews();
    mt_shell::window_background::install(&source, &root, mtm);
    let root_available = root.bounds().size.width - root.dividerThickness();
    root.setPosition_ofDividerAtIndex(root_available * 0.31, 0);
    root.layoutSubtreeIfNeeded();
    let inner_available = inner.bounds().size.height - inner.dividerThickness();
    inner.setPosition_ofDividerAtIndex(inner_available * 0.64, 0);
    inner.layoutSubtreeIfNeeded();
    source.makeFirstResponder(Some(&top));
    let source_ratios = [ratio(&root), ratio(&inner)];
    let _: () = unsafe {
        objc2::msg_send![
            &*top,
            toggleMaximizePane: std::ptr::null::<objc2::runtime::AnyObject>()
        ]
    };
    mt_shell::app::configure_window_restoration_for_probe(&source, mtm, true);
    let restoration_class = unsafe { source.restorationClass() }.expect("restoration class");

    let missing_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let missing_decoder = decoder_from(&missing_encoder);
    let invalid_identifier = restore_window(
        &app,
        restoration_class,
        &missing_decoder,
        "metalterm-terminal-007",
    );
    expect(
        "non-canonical restoration identifiers fail closed",
        invalid_identifier.is_none(),
        format!(
            "restored unexpected window: {}",
            invalid_identifier.is_some()
        ),
    );
    let missing = restore_window(
        &app,
        restoration_class,
        &missing_decoder,
        "metalterm-terminal-27",
    )
    .expect("old archive fallback window");
    assert_header_partition(
        &missing,
        COMPACT_HEADER_LOGICAL_HEIGHT,
        "restored one-pane fallback",
    );
    let missing_pane = assert_single_pane_fallback(&missing);
    expect(
        "an old archive without terminal state restores one focused pane",
        missing_pane.is_some(),
        format!("single focused pane: {}", missing_pane.is_some()),
    );
    if let Some(pane) = missing_pane {
        mt_shell::app::apply_restored_layout_for_probe(&pane);
    }

    let corrupt_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let corrupt = NSData::with_bytes(b"MTRS\x7fcorrupt");
    let corrupt_object: &AnyObject = &corrupt;
    let state_key = NSString::from_str("MTTerminalWindowState");
    unsafe { corrupt_encoder.encodeObject_forKey(Some(corrupt_object), &state_key) };
    let corrupt_decoder = decoder_from(&corrupt_encoder);
    let corrupt = restore_window(
        &app,
        restoration_class,
        &corrupt_decoder,
        "metalterm-terminal-28",
    )
    .expect("corrupt archive fallback window");
    let corrupt_pane = assert_single_pane_fallback(&corrupt);
    expect(
        "a corrupt terminal payload restores one focused pane",
        corrupt_pane.is_some(),
        format!("single focused pane: {}", corrupt_pane.is_some()),
    );
    if let Some(pane) = corrupt_pane {
        mt_shell::app::apply_restored_layout_for_probe(&pane);
    }

    // A wrong secure-coding class used to raise an Objective-C exception under NSCoder's
    // default policy. The shipped decoder must turn it into the same safe one-pane fallback.
    let wrong_class_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let wrong_class_value = NSUUID::UUID();
    let wrong_class_object: &AnyObject = &wrong_class_value;
    let sibling_key = NSString::from_str("MTAppKitSiblingState");
    let sibling_value = NSString::from_str("still-decodable");
    let sibling_object: &AnyObject = &sibling_value;
    unsafe {
        wrong_class_encoder.encodeObject_forKey(Some(wrong_class_object), &state_key);
        wrong_class_encoder.encodeObject_forKey(Some(sibling_object), &sibling_key);
    }
    let wrong_class_decoder = decoder_from(&wrong_class_encoder);
    // The SDK/runtime default is not stable across macOS releases, so force the dangerous
    // policy and prove the production decoder changes it before touching the payload.
    unsafe {
        wrong_class_decoder.setDecodingFailurePolicy(NSDecodingFailurePolicy::RaiseException)
    };
    assert_eq!(
        unsafe { wrong_class_decoder.decodingFailurePolicy() },
        NSDecodingFailurePolicy::RaiseException,
        "the first wrong-class probe must exercise NSCoder's dangerous default"
    );
    let wrong_class = restore_window(
        &app,
        restoration_class,
        &wrong_class_decoder,
        "metalterm-terminal-31",
    )
    .expect("wrong-class archive fallback window");
    let wrong_class_pane = assert_single_pane_fallback(&wrong_class);
    let sibling_after_error =
        unsafe { wrong_class_decoder.decodeObjectOfClass_forKey(NSString::class(), &sibling_key) };
    expect(
        "a wrong Objective-C class cannot poison AppKit's remaining archive",
        wrong_class_pane.is_some()
            && sibling_after_error
                .as_deref()
                .and_then(|object| object.downcast_ref::<NSString>())
                .is_some_and(|value| value.to_string() == "still-decodable"),
        format!(
            "single focused pane: {}, sibling decoded: {}",
            wrong_class_pane.is_some(),
            sibling_after_error.is_some()
        ),
    );
    if let Some(pane) = wrong_class_pane {
        mt_shell::app::apply_restored_layout_for_probe(&pane);
    }

    let recoverable_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    unsafe { recoverable_encoder.encodeObject_forKey(Some(wrong_class_object), &state_key) };
    let recoverable_decoder = decoder_from(&recoverable_encoder);
    unsafe {
        recoverable_decoder.setDecodingFailurePolicy(NSDecodingFailurePolicy::SetErrorAndReturn)
    };
    let recoverable = restore_window(
        &app,
        restoration_class,
        &recoverable_decoder,
        "metalterm-terminal-35",
    )
    .expect("recoverable-policy fallback window");
    expect(
        "wrong-class fallback is stable under both NSCoder failure policies",
        assert_single_pane_fallback(&recoverable).is_some(),
        format!("policy {:?}", unsafe {
            recoverable_decoder.decodingFailurePolicy()
        }),
    );

    assert!(
        top.install_session_output_for_restoration_probe(b"\x1b[2J\x1b[Hlive restoration marker")
    );
    top.pump_session_once_for_restoration_probe();

    let encoder = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let _: () = unsafe {
        objc2::msg_send![
            &*source,
            window: &*source,
            willEncodeRestorableState: &*encoder
        ]
    };
    let replay_path = std::env::temp_dir().join(format!(
        "metalterm-window-restoration-{}.archive",
        std::process::id()
    ));
    let replay_data = encoder.encodedData();
    let replay_written =
        std::fs::write(&replay_path, unsafe { replay_data.as_bytes_unchecked() }).is_ok();
    let replay_status = replay_written
        .then(|| {
            std::process::Command::new(std::env::current_exe().expect("restoration probe path"))
                .arg("--replay-archive")
                .arg(&replay_path)
                .status()
        })
        .transpose()
        .ok()
        .flatten();
    let _ = std::fs::remove_file(&replay_path);
    expect(
        "a fresh process replays the real secure archive without losing layout or snapshot",
        replay_status.is_some_and(|status| status.success()),
        format!("written {replay_written}, child status {replay_status:?}"),
    );
    let decoder = decoder_from(&encoder);
    let restored = restore_window(&app, restoration_class, &decoder, "metalterm-terminal-29")
        .expect("restored window");
    expect(
        "the restoration callback leaves window ordering and Spaces placement to AppKit",
        !restored.isVisible(),
        format!("visible {}", restored.isVisible()),
    );
    assert_header_partition(
        &restored,
        COMPACT_HEADER_LOGICAL_HEIGHT,
        "restored single-tab split tree",
    );
    let restored_root = mt_shell::window_background::pane_root(&restored).expect("pane root");
    let mut restored_panes = Vec::new();
    let mut restored_splits = Vec::new();
    collect_layout(&restored_root, &mut restored_panes, &mut restored_splits);
    let focused = restored
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .and_then(|wanted| {
            restored_panes
                .iter()
                .position(|pane| std::ptr::eq(&**pane, &*wanted))
        });
    if let Some(focused) = focused {
        mt_shell::app::apply_restored_layout_for_probe(&restored_panes[focused]);
    }
    let restored_maximized =
        restored_panes[0].frame().size.width < 1.0 && restored_panes[2].frame().size.height < 1.0;
    if let Some(focused) = focused {
        let _: () = unsafe {
            objc2::msg_send![
                &*restored_panes[focused],
                toggleMaximizePane: std::ptr::null::<objc2::runtime::AnyObject>()
            ]
        };
    }
    let ratios: Vec<f64> = restored_splits.iter().map(|split| ratio(split)).collect();
    expect(
        "the secure archive restores nested splits, ratios, focus and maximize",
        restored_panes.len() == 3
            && restored_splits.len() == 2
            && restored_splits[0].isVertical()
            && !restored_splits[1].isVertical()
            && focused == Some(1)
            && restored_maximized
            && (ratios[0] - source_ratios[0]).abs() < 0.01
            && (ratios[1] - source_ratios[1]).abs() < 0.01,
        format!(
            "panes {}, splits {}, focus {focused:?}, maximized {restored_maximized}, source/restored ratios {source_ratios:?}/{ratios:?}",
            restored_panes.len(),
            restored_splits.len()
        ),
    );
    expect(
        "the focused pane keeps its last visible surface before shell output",
        focused.is_some_and(|focused| {
            restored_panes[focused].restoration_surface_active_for_probe()
                && restored_panes[focused]
                    .restoration_surface_text_for_probe()
                    .contains("live restoration marker")
        }),
        format!("focus {focused:?}"),
    );

    let second_encoder = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let _: () = unsafe {
        objc2::msg_send![
            &*restored,
            window: &*restored,
            willEncodeRestorableState: &*second_encoder
        ]
    };
    let second_decoder = decoder_from(&second_encoder);
    let restored_again = restore_window(
        &app,
        restoration_class,
        &second_decoder,
        "metalterm-terminal-30",
    )
    .expect("second-generation restored window");
    let second_root =
        mt_shell::window_background::pane_root(&restored_again).expect("second pane root");
    let mut second_panes = Vec::new();
    let mut second_splits = Vec::new();
    collect_layout(&second_root, &mut second_panes, &mut second_splits);
    let second_focus = restored_again
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .and_then(|wanted| {
            second_panes
                .iter()
                .position(|pane| std::ptr::eq(&**pane, &*wanted))
        });
    if let Some(focused) = second_focus {
        mt_shell::app::apply_restored_layout_for_probe(&second_panes[focused]);
    }
    let second_ratios: Vec<f64> = second_splits.iter().map(|split| ratio(split)).collect();
    let second_has_collapsed_pane = second_panes.iter().any(|pane| {
        let size = pane.frame().size;
        size.width < 1.0 || size.height < 1.0
    });
    expect(
        "a second save/restore cycle is idempotent after unmaximize",
        second_panes.len() == 3
            && second_splits.len() == 2
            && second_focus == Some(1)
            && !second_has_collapsed_pane
            && second_ratios
                .iter()
                .zip(&ratios)
                .all(|(second, first)| (second - first).abs() < 0.01),
        format!(
            "panes {}, splits {}, focus {second_focus:?}, collapsed {second_has_collapsed_pane}, ratios {second_ratios:?}",
            second_panes.len(),
            second_splits.len()
        ),
    );
    expect(
        "an immediate second save preserves the pending visual surface",
        second_focus.is_some_and(|focused| {
            second_panes[focused].restoration_surface_active_for_probe()
                && second_panes[focused]
                    .restoration_surface_text_for_probe()
                    .contains("live restoration marker")
        }),
        format!("focus {second_focus:?}"),
    );

    // Exercise the v3 custom-tab archive through the real delegate/callback path. This
    // guards the product invariant that one NSWindow restores ordered live tab trees and
    // their per-tab focus, rather than recreating an AppKit native tab group.
    let multi_source = window(mtm);
    let first_tab = terminal(mtm, frame, &context);
    mt_shell::window_background::install(&multi_source, &first_tab, mtm);
    multi_source.makeFirstResponder(Some(&first_tab));
    let second_left = terminal(mtm, frame, &context);
    let second_right = terminal(mtm, frame, &context);
    let second_root = PaneSplitView::new(mtm, frame, true);
    second_root.addSubview(&second_left);
    second_root.addSubview(&second_right);
    second_root.adjustSubviews();
    assert!(mt_shell::window_background::append_tab(
        &multi_source,
        &second_root,
        mtm,
        "/tmp/restored-second"
    ));
    multi_source.makeFirstResponder(Some(&second_right));
    mt_shell::app::configure_window_restoration_for_probe(&multi_source, mtm, true);
    let multi_encoder = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let _: () = unsafe {
        objc2::msg_send![
            &*multi_source,
            window: &*multi_source,
            willEncodeRestorableState: &*multi_encoder
        ]
    };
    let multi_decoder = decoder_from(&multi_encoder);
    let multi_restored = restore_window(
        &app,
        restoration_class,
        &multi_decoder,
        "metalterm-terminal-39",
    )
    .expect("multi-tab restored window");
    assert_header_partition(
        &multi_restored,
        EXPANDED_HEADER_LOGICAL_HEIGHT,
        "restored multi-tab selected tree",
    );
    let multi_header = mt_shell::window_background::tab_header_snapshot(&multi_restored);
    let mut selected_panes = Vec::new();
    let mut selected_splits = Vec::new();
    collect_layout(
        &mt_shell::window_background::pane_root(&multi_restored).expect("selected tab root"),
        &mut selected_panes,
        &mut selected_splits,
    );
    let selected_focus = multi_restored
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok());
    if let Some(focus) = selected_focus.as_deref() {
        mt_shell::app::apply_restored_layout_for_probe(focus);
    }
    let selected_focus_is_right = selected_focus
        .as_deref()
        .is_some_and(|focus| std::ptr::eq(focus, &*selected_panes[1]));
    assert!(mt_shell::window_background::select_tab(&multi_restored, 0));
    let first_root = mt_shell::window_background::pane_root(&multi_restored).expect("first root");
    let first_pane = first_root
        .downcast_ref::<TerminalView>()
        .expect("first tab remains a terminal pane");
    let first_focus_restored = multi_restored
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .is_some_and(|focus| std::ptr::eq(&*focus, first_pane));
    assert!(mt_shell::window_background::select_tab(&multi_restored, 1));
    let second_focus_restored = multi_restored
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .is_some_and(|focus| std::ptr::eq(&*focus, &*selected_panes[1]));
    expect(
        "one NSWindow restores custom tab order, selection, labels, trees and per-tab focus",
        mt_shell::window_background::tab_count(&multi_restored) == 2
            && multi_header.count == 2
            && multi_header.selected == Some(1)
            && multi_header.labels.get(1).map(String::as_str) == Some("/tmp/restored-second")
            && !multi_header.native_bar_visible
            && selected_panes.len() == 2
            && selected_splits.len() == 1
            && selected_focus_is_right
            && first_focus_restored
            && second_focus_restored,
        format!(
            "tabs/header {}/{}, selected {:?}, labels {:?}, panes/splits {}/{}, focus selected/first/back {selected_focus_is_right}/{first_focus_restored}/{second_focus_restored}, native {}",
            mt_shell::window_background::tab_count(&multi_restored),
            multi_header.count,
            multi_header.selected,
            multi_header.labels,
            selected_panes.len(),
            selected_splits.len(),
            multi_header.native_bar_visible,
        ),
    );

    let fresh_output_replaced_snapshot = second_focus.is_some_and(|focused| {
        let pane = &second_panes[focused];
        let was_cold = pane.restoration_surface_active_for_probe();
        let installed = pane
            .install_session_output_for_restoration_probe(b"\x1b[2J\x1b[Hfresh replacement output");
        let survived_until_parse = pane.restoration_surface_active_for_probe();
        pane.pump_session_once_for_restoration_probe();
        let text = pane.restoration_surface_text_for_probe();
        was_cold
            && installed
            && survived_until_parse
            && !pane.restoration_surface_active_for_probe()
            && text.contains("fresh replacement output")
            && !text.contains("live restoration marker")
    });
    expect(
        "the real parser pump replaces the cold surface only after fresh visible output",
        fresh_output_replaced_snapshot,
        format!("focus {second_focus:?}, replaced {fresh_output_replaced_snapshot}"),
    );

    let restored_cwd = "/private/tmp/metalterm-restored-cwd";
    let mut cwd_bytes = Vec::new();
    cwd_bytes.extend_from_slice(b"MTRS");
    cwd_bytes.push(2); // WindowState v2.
    cwd_bytes.push(0); // Pane.
    cwd_bytes.push(1); // Focused.
    cwd_bytes.extend_from_slice(&(restored_cwd.len() as u16).to_le_bytes());
    cwd_bytes.extend_from_slice(restored_cwd.as_bytes());
    cwd_bytes.extend_from_slice(&0u16.to_le_bytes()); // No visual surfaces.
    let cwd_encoder = NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let cwd_data = NSData::with_bytes(&cwd_bytes);
    let cwd_object: &AnyObject = &cwd_data;
    unsafe { cwd_encoder.encodeObject_forKey(Some(cwd_object), &state_key) };
    let cwd_decoder = decoder_from(&cwd_encoder);
    let cwd_window = restore_window(
        &app,
        restoration_class,
        &cwd_decoder,
        "metalterm-terminal-33",
    )
    .expect("cwd restored window");
    let cwd_pane = assert_single_pane_fallback(&cwd_window).expect("cwd restored pane");
    let cwd_second_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let _: () = unsafe {
        objc2::msg_send![
            &*cwd_window,
            window: &*cwd_window,
            willEncodeRestorableState: &*cwd_second_encoder
        ]
    };
    let cwd_second_decoder = decoder_from(&cwd_second_encoder);
    let cwd_window_again = restore_window(
        &app,
        restoration_class,
        &cwd_second_decoder,
        "metalterm-terminal-34",
    )
    .expect("second-generation cwd window");
    let cwd_pane_again =
        assert_single_pane_fallback(&cwd_window_again).expect("second-generation cwd pane");
    expect(
        "restored local CWD survives an immediate re-encode before OSC 7",
        cwd_pane.session_cwd().as_deref() == Some(restored_cwd)
            && cwd_pane_again.session_cwd().as_deref() == Some(restored_cwd),
        format!(
            "first {:?}, second {:?}",
            cwd_pane.session_cwd(),
            cwd_pane_again.session_cwd()
        ),
    );

    let live_cwd_window = window(mtm);
    let live_cwd_pane = terminal(mtm, frame, &context);
    mt_shell::window_background::install(&live_cwd_window, &live_cwd_pane, mtm);
    mt_shell::app::configure_window_restoration_for_probe(&live_cwd_window, mtm, true);
    let live_cwd_previous = mt_shell::app::set_window_restoration_enabled_for_probe(true);
    let _ = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let live_cwd = "/private/tmp/metalterm-live-osc7";
    assert!(live_cwd_pane.install_session_output_for_restoration_probe(
        b"\x1b]7;file://localhost/private/tmp/metalterm-live-osc7\x07"
    ));
    live_cwd_pane.pump_session_once_for_restoration_probe();
    let local_cwd_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();

    let local_cwd_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let _: () = unsafe {
        objc2::msg_send![
            &*live_cwd_window,
            window: &*live_cwd_window,
            willEncodeRestorableState: &*local_cwd_encoder
        ]
    };
    let local_cwd_decoder = decoder_from(&local_cwd_encoder);
    let local_cwd_restored = restore_window(
        &app,
        restoration_class,
        &local_cwd_decoder,
        "metalterm-terminal-36",
    )
    .expect("live OSC 7 local CWD window");
    let local_cwd_restored_pane =
        assert_single_pane_fallback(&local_cwd_restored).expect("live local CWD pane");
    let _ = mt_shell::app::take_window_restoration_invalidations_for_probe();

    assert!(live_cwd_pane.enqueue_session_output_for_restoration_probe(
        b"\x1b]7;file://definitely-remote.invalid/private/tmp/remote-project\x07"
    ));
    live_cwd_pane.pump_session_once_for_restoration_probe();
    let remote_cwd_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let remote_cwd_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let _: () = unsafe {
        objc2::msg_send![
            &*live_cwd_window,
            window: &*live_cwd_window,
            willEncodeRestorableState: &*remote_cwd_encoder
        ]
    };
    let remote_cwd_decoder = decoder_from(&remote_cwd_encoder);
    let remote_cwd_restored = restore_window(
        &app,
        restoration_class,
        &remote_cwd_decoder,
        "metalterm-terminal-37",
    )
    .expect("remote OSC 7 window");
    let remote_cwd_restored_pane =
        assert_single_pane_fallback(&remote_cwd_restored).expect("remote CWD pane");
    expect(
        "real OSC 7 pumps invalidate and persist only local replacement directories",
        local_cwd_invalidations > 0
            && local_cwd_restored_pane.session_cwd().as_deref() == Some(live_cwd)
            && remote_cwd_invalidations > 0
            && live_cwd_pane.session_cwd().is_none()
            && remote_cwd_restored_pane.session_cwd().is_none(),
        format!(
            "invalidations {local_cwd_invalidations}/{remote_cwd_invalidations}, local {:?}, remote live/restored {:?}/{:?}",
            local_cwd_restored_pane.session_cwd(),
            live_cwd_pane.session_cwd(),
            remote_cwd_restored_pane.session_cwd()
        ),
    );
    mt_shell::app::set_window_restoration_enabled_for_probe(live_cwd_previous);

    // AppKit retains delayed-selector arguments. Closing before that selector runs must
    // revoke its one-shot token, purge every side table, and never create a PendingSession.
    let pending_before = mt_shell::app::restored_pending_counts_for_probe();
    let close_before_encoder =
        NSKeyedArchiver::initRequiringSecureCoding(NSKeyedArchiver::alloc(), true);
    let close_before_decoder = decoder_from(&close_before_encoder);
    let close_before = restore_window(
        &app,
        restoration_class,
        &close_before_decoder,
        "metalterm-terminal-32",
    )
    .expect("close-before-start restored window");
    let close_before_pane =
        assert_single_pane_fallback(&close_before).expect("close-before-start pane");
    let pending_queued = mt_shell::app::restored_pending_counts_for_probe();
    close_before.close();
    mt_shell::app::start_restored_view_for_probe(&close_before_pane);
    let pending_after = mt_shell::app::restored_pending_counts_for_probe();
    expect(
        "closing before delayed restoration start cannot spawn an orphan shell",
        pending_queued.0 == pending_before.0 + 1
            && pending_queued.2 == pending_before.2 + 1
            && pending_after == pending_before
            && !close_before_pane.has_pending_initial_session_for_probe(),
        format!(
            "tables {pending_before:?}->{pending_queued:?}->{pending_after:?}, pending session {}",
            close_before_pane.has_pending_initial_session_for_probe()
        ),
    );

    // Every user mutation that changes the encoded state must dirty the window. These
    // assertions use the shipped mutation methods; the counter itself is debug-only and
    // therefore adds no release-path work.
    let mutation = window(mtm);
    let mutation_pane = terminal(mtm, frame, &context);
    mt_shell::window_background::install(&mutation, &mutation_pane, mtm);
    mt_shell::app::configure_window_restoration_for_probe(&mutation, mtm, true);
    let previous = mt_shell::app::set_window_restoration_enabled_for_probe(true);
    let _ = mt_shell::app::take_window_restoration_invalidations_for_probe();

    mutation_pane.split_for_restoration_probe();
    let split_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let mutation_root = mt_shell::window_background::pane_root(&mutation).expect("mutation root");
    let mut mutation_panes = Vec::new();
    let mut mutation_splits = Vec::new();
    collect_layout(&mutation_root, &mut mutation_panes, &mut mutation_splits);
    expect(
        "splitting a pane invalidates the encoded tree exactly once",
        split_invalidations == 1 && mutation_panes.len() == 2,
        format!(
            "invalidations {split_invalidations}, panes {}",
            mutation_panes.len()
        ),
    );

    mutation.makeFirstResponder(Some(&mutation_pane));
    let focus_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "changing the focused pane invalidates focus state",
        focus_invalidations > 0,
        format!("invalidations {focus_invalidations}"),
    );

    mutation_pane.resize_for_restoration_probe(1.0);
    let resize_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "keyboard divider resize invalidates ratios",
        resize_invalidations > 0,
        format!("invalidations {resize_invalidations}"),
    );

    mutation_pane.equalize_for_restoration_probe();
    let equalize_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "equalizing splits invalidates ratios",
        equalize_invalidations > 0,
        format!("invalidations {equalize_invalidations}"),
    );

    let dragged_split = &mutation_splits[0];
    let first_frame = dragged_split
        .subviews()
        .iter()
        .next()
        .expect("first split pane")
        .frame();
    let start = dragged_split.convertPoint_toView(
        NSPoint::new(
            first_frame.origin.x + first_frame.size.width,
            dragged_split.bounds().size.height * 0.5,
        ),
        None,
    );
    let end = NSPoint::new(start.x + 40.0, start.y);
    let before_drag = ratio(dragged_split);
    let down = mouse_event(NSEventType::LeftMouseDown, &mutation, start);
    let dragged = mouse_event(NSEventType::LeftMouseDragged, &mutation, end);
    let up = mouse_event(NSEventType::LeftMouseUp, &mutation, end);
    app.postEvent_atStart(&up, false);
    app.postEvent_atStart(&dragged, true);
    let _: () = unsafe { objc2::msg_send![&**dragged_split, mouseDown: &*down] };
    let drag_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let after_drag = ratio(dragged_split);
    expect(
        "a real divider drag invalidates its ratio exactly once",
        drag_invalidations == 1 && (after_drag - before_drag).abs() > 0.01,
        format!("invalidations {drag_invalidations}, ratio {before_drag:.4}->{after_drag:.4}"),
    );

    mutation_pane.toggle_maximized_for_restoration_probe();
    let maximize_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    mutation_pane.toggle_maximized_for_restoration_probe();
    let unmaximize_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "maximize and unmaximize both invalidate saved visibility",
        maximize_invalidations > 0 && unmaximize_invalidations > 0,
        format!("maximize {maximize_invalidations}, unmaximize {unmaximize_invalidations}"),
    );

    // The split path intentionally creates a production Session. Reap its child before
    // exercising the pane-close mutation so this short-lived probe cannot leave detached
    // cleanup racing process exit.
    mutation_panes[1].shutdown_session_for_restoration_probe();
    let closed = mutation_panes[1].close_for_restoration_probe();
    let close_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "closing a pane invalidates and collapses the tree",
        closed && close_invalidations > 0,
        format!("closed {closed}, invalidations {close_invalidations}"),
    );

    let mutation_added_tab = terminal(mtm, frame, &context);
    let _ = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let added = mt_shell::window_background::append_tab(
        &mutation,
        &mutation_added_tab,
        mtm,
        "/tmp/mutation-tab",
    );
    let add_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let selected = mt_shell::window_background::select_tab(&mutation, 0);
    let select_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let reordered = mt_shell::window_background::reorder_tab_for_probe(&mutation, 0, 2);
    let reorder_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    assert!(mt_shell::window_background::select_tab(&mutation, 0));
    let _ = mt_shell::app::take_window_restoration_invalidations_for_probe();
    mt_shell::tabmenu::apply_rename(&mutation, "archived-name");
    let rename_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let tab_closed = mt_shell::window_background::close_selected_tab(&mutation);
    let tab_close_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "custom tab add, select, reorder, rename and close each invalidate the v3 archive",
        added
            && selected
            && reordered
            && tab_closed
            && add_invalidations > 0
            && select_invalidations > 0
            && reorder_invalidations > 0
            && rename_invalidations > 0
            && tab_close_invalidations > 0
            && mt_shell::window_background::tab_count(&mutation) == 1,
        format!(
            "actions {added}/{selected}/{reordered}/{tab_closed}, invalidations add/select/reorder/rename/close {add_invalidations}/{select_invalidations}/{reorder_invalidations}/{rename_invalidations}/{tab_close_invalidations}"
        ),
    );

    mt_shell::app::set_window_restoration_enabled_for_probe(false);
    mt_shell::app::invalidate_window_restoration_for_probe(&mutation);
    let disabled_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    mt_shell::app::set_window_restoration_enabled_for_probe(true);
    mt_shell::app::invalidate_window_restoration_for_probe(&off);
    let non_restorable_invalidations =
        mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "disabled or non-restorable windows pay no invalidation work",
        disabled_invalidations == 0 && non_restorable_invalidations == 0,
        format!("disabled {disabled_invalidations}, non-restorable {non_restorable_invalidations}"),
    );
    let _ = mt_shell::app::take_window_restoration_invalidations_for_probe();
    let restorable_windows = app
        .windows()
        .iter()
        .filter(|window| window.isRestorable())
        .count();
    mt_shell::updater::invoke_will_install_update_for_probe(mtm);
    let install_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    mt_shell::updater::invoke_will_relaunch_application_for_probe(mtm);
    let relaunch_invalidations = mt_shell::app::take_window_restoration_invalidations_for_probe();
    expect(
        "both real Sparkle callbacks invalidate every restorable window for a fresh snapshot",
        install_invalidations == restorable_windows && relaunch_invalidations == restorable_windows,
        format!(
            "install/relaunch invalidations {install_invalidations}/{relaunch_invalidations}, windows {restorable_windows}"
        ),
    );
    mt_shell::app::set_window_restoration_enabled_for_probe(previous);
    mt_shell::app::preserve_frame_for_restoration_probe(&source, mtm);
    mt_shell::app::preserve_frame_for_restoration_probe(&restored, mtm);
    mt_shell::app::configure_window_restoration_for_probe(&source, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&restored, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&restored_again, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&multi_source, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&multi_restored, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&missing, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&corrupt, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&live_cwd_window, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&local_cwd_restored, mtm, false);
    mt_shell::app::configure_window_restoration_for_probe(&remote_cwd_restored, mtm, false);
    mt_shell::app::preserve_frame_for_restoration_probe(&mutation, mtm);
    mt_shell::app::configure_window_restoration_for_probe(&mutation, mtm, false);
    top.shutdown_session_for_restoration_probe();
    for pane in &second_panes {
        pane.shutdown_session_for_restoration_probe();
    }
    for pane in &selected_panes {
        pane.shutdown_session_for_restoration_probe();
    }
    live_cwd_pane.shutdown_session_for_restoration_probe();
    source.close();
    restored.close();
    restored_again.close();
    multi_source.close();
    multi_restored.close();
    missing.close();
    corrupt.close();
    wrong_class.close();
    recoverable.close();
    cwd_window.close();
    cwd_window_again.close();
    live_cwd_window.close();
    local_cwd_restored.close();
    remote_cwd_restored.close();
    mutation.close();

    first.close();
    second.close();
    historical.close();
    added_tab.close();
    off.close();
    NSWindow::removeFrameUsingName(&historical_name, mtm);
    let pending_final = mt_shell::app::restored_pending_counts_for_probe();
    expect(
        "closing every restored window releases all delayed restoration state",
        pending_final == (0, 0, 0),
        format!("pending tables {pending_final:?}"),
    );
    if failures.is_empty() {
        println!(
            "\nwindow restoration: off, identity, migration/fallback and split archive passed"
        );
    } else {
        eprintln!("\nwindow restoration: {} failed", failures.len());
        for failure in failures {
            eprintln!("  - {failure}");
        }
        std::process::exit(1);
    }
}

#[cfg(not(debug_assertions))]
fn main() {
    println!("window_restoration: debug-only AppKit probe skipped in release mode");
}
