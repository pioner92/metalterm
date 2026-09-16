//! Does a split survive its own view-tree surgery?
//!
//! The first `⌘D` moves the pane that is currently the window's *content view* into a
//! freshly built `NSSplitView` that is not in a window yet, so AppKit sends that pane
//! `viewDidMoveToWindow` with **no window**, halfway through `addSubview:`. The second
//! `⌘D` does the opposite — it hangs a new split inside a parent that is already in the
//! window, so the panes arrive *into* one. Both directions run every override
//! `TerminalView` has, and every one of those runs inside `view::guard`, which swallows
//! what goes wrong. So "it did not crash" proves nothing here: the reading is
//! `guard_failures()`.
//!
//! This test exists because `7be6630` reached master with a deterministic abort on the
//! very first `⌘D`. It made `resize_drawable` draw a frame on *every* geometry change
//! rather than only during a live resize — including the window-less one above — and the
//! resulting Objective-C exception unwound into `catch_unwind`, which cannot catch a
//! foreign exception and aborts the process. 146 mt-shell unit tests passed over that
//! commit. Not one of them put a `TerminalView` in a window, so not one of them could
//! have caught it. This one does.
//!
//! `harness = false`: AppKit is main-thread only, and libtest runs each `#[test]` on a
//! spawned thread, where `MainThreadMarker::new()` is `None`.
//!
//! The window is parked far off screen under `Prohibited` activation policy: nothing
//! appears, and no keystroke is synthesised — the two split commands are sent as the
//! selectors the menu items and the chords both carry, so this is the shipped path.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadOnly, Message, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent,
    NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSPasteboardTypeFileURL, NSSplitView,
    NSView, NSWindow, NSWindowButton, NSWindowDidChangeScreenNotification, NSWindowStyleMask,
    NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
    NSWorkspaceScreensDidWakeNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSNotificationCenter, NSObjectProtocol, NSPoint, NSRect, NSRunLoop,
    NSSize, NSString,
};

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
use mt_shell::TerminalView;
use mt_shell::view::guard_failures;

fn pump(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

fn exactly_one_delivery(before: u64, after: u64) -> bool {
    !cfg!(debug_assertions) || after == before + 1
}

/// Every `TerminalView` under `view`, however deeply the splits nest. `split_terminal`
/// builds two-child splits and nests them, so depth grows with each `⌘D`.
fn panes_under(view: &NSView, out: &mut Vec<Retained<TerminalView>>) {
    if let Some(pane) = view.downcast_ref::<TerminalView>() {
        out.push(pane.retain());
        return;
    }
    for sub in view.subviews() {
        panes_under(&sub, out);
    }
}

fn panes(window: &NSWindow) -> Vec<Retained<TerminalView>> {
    let mut out = Vec::new();
    if let Some(content) = window.contentView() {
        panes_under(&content, &mut out);
    }
    out
}

/// How many panes have registered for a file drag.
fn panes_accepting_files(window: &NSWindow) -> usize {
    // SAFETY: AppKit initializes this process-wide constant.
    let file_url = unsafe { NSPasteboardTypeFileURL };
    panes(window)
        .iter()
        .filter(|pane| {
            pane.registeredDraggedTypes()
                .iter()
                .any(|ty| &*ty == file_url)
        })
        .count()
}

fn divider_position(split: &NSSplitView) -> Option<f64> {
    let subviews = split.subviews();
    let first = subviews.iter().next()?.frame();
    Some(first.origin.x + first.size.width)
}

fn menu_item_for_chord(
    menu: &NSMenu,
    chars: &str,
    flags: NSEventModifierFlags,
) -> Option<Retained<NSMenuItem>> {
    for item in menu.itemArray().iter() {
        if let Some(submenu) = item.submenu()
            && let Some(found) = menu_item_for_chord(&submenu, chars, flags)
        {
            return Some(found);
        }
        if item.keyEquivalent().to_string() == chars && item.keyEquivalentModifierMask() == flags {
            return Some(item.retain());
        }
    }
    None
}

fn right_click(view: &NSView, window: &NSWindow) -> Retained<NSEvent> {
    let bounds = view.bounds();
    let centre = NSPoint::new(bounds.size.width * 0.5, bounds.size.height * 0.5);
    let in_window = view.convertPoint_toView(centre, None);
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::RightMouseDown,
        in_window,
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        0.0,
    )
    .expect("right-click event")
}

/// Sends a menu-owned chord through the real main menu. Divider chords deliberately are
/// not claimed by `TerminalView`; the menu key equivalent is their live path.
///
/// `Prohibited` keeps this fixture invisible, but also means NSApp has no key window from
/// which to begin an untargeted menu action. Point the actual item at this window's actual
/// first responder for the duration of `performKeyEquivalent:`. The event still has to
/// resolve the shipped item and the item still sends its shipped selector; only AppKit's
/// unavailable key-window lookup is supplied explicitly.
fn send_menu_chord(
    app: &NSApplication,
    window: &NSWindow,
    chars: &str,
    key_code: u16,
    flags: NSEventModifierFlags,
) -> bool {
    let text = NSString::from_str(chars);
    let Some(event) =
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::ZERO,
            flags,
            0.0,
            window.windowNumber(),
            None,
            &text,
            &text,
            false,
            key_code,
        )
    else {
        return false;
    };
    let Some(menu) = app.mainMenu() else {
        return false;
    };
    let Some(item) = menu_item_for_chord(&menu, chars, flags) else {
        return false;
    };
    let Some(responder) = window.firstResponder() else {
        return false;
    };
    let previous = item.target();
    unsafe { item.setTarget(Some(&*responder)) };
    let claimed = menu.performKeyEquivalent(&event);
    unsafe { item.setTarget(previous.as_deref()) };
    claimed
}

fn main() {
    // `cargo nextest` asks every test binary for `--list --format terse` before running it
    // and expects libtest's `<name>: test` lines back; without this the probe ran the whole
    // suite and nextest refused the binary. The suite is one test to it, so it answers with
    // one line — and with **nothing** when the probe carries `--ignored`, because that is
    // the second probe nextest makes to learn which tests are `#[ignore]`d, and a suite that
    // answers both is filed as ignored and silently skipped. `cargo test` never passes
    // `--list` and is unaffected, and the filter arguments nextest passes afterwards
    // (`--exact`, `--nocapture`) were always ignored.
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--list") {
        if !args.iter().any(|a| a == "--ignored") {
            println!("pane_lifecycle: test");
        }
        return;
    }
    mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
    mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    mt_shell::menu::install(mtm, &app);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let size = NSSize::new(900.0, 600.0);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(-9000.0, -9000.0), size),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("pane-lifecycle"));
    unsafe { window.setReleasedWhenClosed(false) };

    let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("no renderer");
    let first = TerminalView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), size), renderer);
    first.set_window_display_id_for_test(41);
    first.start_display_link();
    let before_window_link = first.display_link_lifecycle_for_test();
    mt_shell::window_background::install(&window, &first, mtm);
    window.makeFirstResponder(Some(&first));
    // On screen, off screen: the layer has to be real, or `resize_drawable` never gets
    // past its one-pixel floor and the callback under test does nothing at all.
    window.makeKeyAndOrderFront(None);
    // Both, in `app::install_terminal`'s order. The session matters because the renderer
    // only draws once it has one; the display link matters more — it is what owns drawable
    // acquisition, so a pane without one cannot reproduce the raise at all. A first version
    // of this test skipped it and watched the first split come back clean.
    first.start_clock();
    first.start_display_link();
    pump(0.6);
    let before_redundant_start = first.display_link_lifecycle_for_test();
    first.start_display_link();
    let after_redundant_start = first.display_link_lifecycle_for_test();

    let mut problems: Vec<String> = Vec::new();
    let mut expect = |what: &str, ok: bool, detail: String| {
        println!("{} {what}: {detail}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            problems.push(format!("{what}: {detail}"));
        }
    };

    expect(
        "a window with one pane is quiet",
        guard_failures() == 0 && panes(&window).len() == 1,
        format!(
            "{} panes, {} guard failures",
            panes(&window).len(),
            guard_failures()
        ),
    );
    expect(
        "a display link cannot bind before the view has a window",
        before_window_link.0.is_none(),
        format!("pre-window lifecycle {before_window_link:?}"),
    );
    expect(
        "starting an already-running display link is idempotent",
        after_redundant_start == before_redundant_start,
        format!("{before_redundant_start:?} -> {after_redundant_start:?}"),
    );

    // Moving a selected tab root between two already-existing windows does not move
    // either NSWindow and therefore need not produce NSWindowDidChangeScreenNotification.
    // Model that view-owned boundary directly: attachment to the same display is quiet;
    // attachment to a different display replaces exactly one clock and preserves its
    // paused state. The override keeps this deterministic on single-display CI hosts.
    let after_initial_display = first.display_link_lifecycle_for_test();
    first.set_display_link_paused_for_test(true);
    first.reconcile_window_display_for_test();
    let after_same_display = first.display_link_lifecycle_for_test();
    first.set_window_display_id_for_test(42);
    first.reconcile_window_display_for_test();
    let after_cross_display = first.display_link_lifecycle_for_test();
    let cross_display_paused = first.display_link_paused_for_test();
    expect(
        "a cross-window display change rebinds once without same-display churn",
        after_initial_display.0.is_some()
            && after_same_display == after_initial_display
            && after_cross_display.0.is_some()
            && after_cross_display.0 != after_same_display.0
            && exactly_one_delivery(after_same_display.1, after_cross_display.1)
            && cross_display_paused == Some(true),
        format!(
            "lifecycle {after_initial_display:?} -> {after_same_display:?} -> \
             {after_cross_display:?}, paused={cross_display_paused:?}"
        ),
    );
    first.set_display_link_paused_for_test(false);

    // `viewDidMoveToWindow` may register the same view repeatedly during pane surgery.
    // Deliberately replay that path twice; one notification must still mean one rebind.
    first.refresh_window_observers_for_test();
    first.refresh_window_observers_for_test();
    first.force_active_for_test();
    let before_wrong_center = first.display_link_lifecycle_for_test();
    unsafe {
        NSNotificationCenter::defaultCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
    }
    let after_wrong_center = first.display_link_lifecycle_for_test();
    expect(
        "screen wake is observed only on NSWorkspace's notification center",
        after_wrong_center == before_wrong_center,
        format!("{before_wrong_center:?} -> {after_wrong_center:?}"),
    );

    let before_wake = first.resize_snapshot();
    let before_wake_lifecycle = first.display_link_lifecycle_for_test();
    first.set_display_timestamp_for_test(1.0);
    let workspace = NSWorkspace::sharedWorkspace();
    unsafe {
        workspace
            .notificationCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
    }
    let wake_timestamp = first.display_timestamp_for_test();
    pump(0.2);
    let after_wake = first.resize_snapshot();
    let after_wake_lifecycle = first.display_link_lifecycle_for_test();
    expect(
        "one screen wake performs one rebind, one frame, and resumes the clock",
        before_wake_lifecycle.0.is_some()
            && after_wake_lifecycle.0.is_some()
            && exactly_one_delivery(before_wake_lifecycle.1, after_wake_lifecycle.1)
            && exactly_one_delivery(before_wake_lifecycle.3, after_wake_lifecycle.3)
            && wake_timestamp > 1.0
            && after_wake.display_ticks > before_wake.display_ticks
            && after_wake.submitted_frames > before_wake.submitted_frames,
        format!(
            "lifecycle {:?} -> {:?}, timestamp 1 -> {wake_timestamp}, ticks {} -> {}, \
             frames {} -> {}",
            before_wake_lifecycle,
            after_wake_lifecycle,
            before_wake.display_ticks,
            after_wake.display_ticks,
            before_wake.submitted_frames,
            after_wake.submitted_frames
        ),
    );

    let before_screen = first.resize_snapshot();
    let before_screen_lifecycle = first.display_link_lifecycle_for_test();
    first.set_window_display_id_for_test(43);
    unsafe {
        NSNotificationCenter::defaultCenter().postNotificationName_object(
            NSWindowDidChangeScreenNotification,
            Some(window.as_ref()),
        );
    }
    pump(0.2);
    let after_screen = first.resize_snapshot();
    let after_screen_lifecycle = first.display_link_lifecycle_for_test();
    expect(
        "a window screen change performs one rebind and resumes the clock",
        before_screen_lifecycle.0.is_some()
            && after_screen_lifecycle.0.is_some()
            && exactly_one_delivery(before_screen_lifecycle.1, after_screen_lifecycle.1)
            && exactly_one_delivery(before_screen_lifecycle.2, after_screen_lifecycle.2)
            && after_screen.display_ticks > before_screen.display_ticks,
        format!(
            "lifecycle {:?} -> {:?}, ticks {} -> {}",
            before_screen_lifecycle,
            after_screen_lifecycle,
            before_screen.display_ticks,
            after_screen.display_ticks
        ),
    );

    // Live resize deliberately owns presentation and removes the asynchronous link. A
    // display transition inside that interval must not create a competing clock; the
    // paired end callback binds one clock to whichever display is current by then.
    let before_live_resize = first.resize_snapshot();
    let before_live_resize_lifecycle = first.display_link_lifecycle_for_test();
    let _: () = unsafe { msg_send![&*first, viewWillStartLiveResize] };
    let during_live_resize = first.display_link_lifecycle_for_test();
    unsafe {
        workspace
            .notificationCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
        NSNotificationCenter::defaultCenter().postNotificationName_object(
            NSWindowDidChangeScreenNotification,
            Some(window.as_ref()),
        );
    }
    let after_live_resize_notifications = first.display_link_lifecycle_for_test();
    let _: () = unsafe { msg_send![&*first, viewDidEndLiveResize] };
    pump(0.2);
    let after_live_resize = first.resize_snapshot();
    let after_live_resize_lifecycle = first.display_link_lifecycle_for_test();
    expect(
        "display transitions respect live-resize clock ownership",
        before_live_resize_lifecycle.0.is_some()
            && during_live_resize.0.is_none()
            && after_live_resize_notifications.0.is_none()
            && after_live_resize_notifications.1 == before_live_resize_lifecycle.1
            && exactly_one_delivery(during_live_resize.2, after_live_resize_notifications.2)
            && exactly_one_delivery(during_live_resize.3, after_live_resize_notifications.3)
            && after_live_resize_lifecycle.0.is_some()
            && after_live_resize.display_ticks > before_live_resize.display_ticks,
        format!(
            "lifecycle {before_live_resize_lifecycle:?} -> {during_live_resize:?} -> \
             {after_live_resize_notifications:?} -> {after_live_resize_lifecycle:?}, \
             ticks {} -> {}",
            before_live_resize.display_ticks, after_live_resize.display_ticks
        ),
    );

    let context = first
        .menuForEvent(&right_click(&first, &window))
        .expect("default terminal returned no context menu");
    let context_titles: Vec<_> = context
        .itemArray()
        .iter()
        .map(|item| item.title().to_string())
        .collect();
    expect(
        "the context menu has stable rows",
        context_titles
            == [
                "Copy",
                "Paste",
                "",
                "Split Right",
                "Split Left",
                "Split Down",
                "Split Up",
                "",
                "Clear Buffer",
            ],
        format!("{context_titles:?}"),
    );
    let pane: &AnyObject = first.as_ref();
    let targets_clicked_pane = context.itemArray().iter().all(|item| {
        item.isSeparatorItem()
            || item
                .target()
                .as_deref()
                .is_some_and(|target| std::ptr::eq(target, pane))
    });
    let target_implements_every_action = context.itemArray().iter().all(|item| {
        item.isSeparatorItem()
            || item
                .action()
                .is_some_and(|action| first.respondsToSelector(action))
    });
    expect(
        "every context action targets a pane that implements it",
        !context.autoenablesItems() && targets_clicked_pane && target_implements_every_action,
        format!(
            "autoenables={}, clicked-pane targets={targets_clicked_pane}, actions implemented={target_implements_every_action}",
            context.autoenablesItems()
        ),
    );
    let copy_enabled = context
        .itemAtIndex(0)
        .expect("context menu has no Copy item")
        .isEnabled();
    expect(
        "Copy is disabled without a selection",
        !copy_enabled,
        format!("Copy enabled {copy_enabled}"),
    );

    let frame_view = window
        .contentView()
        .and_then(|content| unsafe { content.superview() })
        .expect("the content view has no frame view");
    let mut traffic_light_branch = window
        .standardWindowButton(NSWindowButton::CloseButton)
        .and_then(|button| unsafe { button.superview() })
        .expect("the close button has no titlebar host");
    loop {
        let parent = unsafe { traffic_light_branch.superview() }
            .expect("the titlebar branch never reached the frame view");
        if std::ptr::eq(&*parent, &*frame_view) {
            break;
        }
        traffic_light_branch = parent;
    }
    let traffic_light_frontmost = frame_view
        .subviews()
        .iter()
        .last()
        .is_some_and(|view| std::ptr::eq(&*view, &*traffic_light_branch));
    expect(
        "the titlebar controls stay above the layer-backed terminal",
        traffic_light_frontmost,
        format!("titlebar branch frontmost {traffic_light_frontmost}"),
    );

    // One stable container owns one optional system backdrop for the entire window.
    // Off and a fully opaque surface must both release it, which is the structural
    // guarantee that those paths retain no NSVisualEffectView compositor work.
    let initial_backdrop = mt_shell::window_background::backdrop_snapshot(&window);
    expect(
        "the default opaque path has no compositor backdrop",
        initial_backdrop.installed
            && initial_backdrop.count == 0
            && initial_backdrop.applied_radius == 0
            && !initial_backdrop.private_api_initialized
            && window.hasShadow()
            && window.isOpaque(),
        format!("{initial_backdrop:?}, window opaque {}", window.isOpaque()),
    );
    {
        let settings = mt_gpu::settings_store::shared();
        let mut settings = settings.borrow_mut();
        settings.set(
            mt_core::Field::WindowOpacity,
            &mt_core::Value::Float(f64::NAN),
        );
        settings.set(mt_core::Field::BackgroundBlur, &mt_core::Value::Int(64));
    }
    mt_shell::window_background::sync(&window);
    let non_finite_opacity = mt_shell::window_background::backdrop_snapshot(&window);
    expect(
        "a non-finite opacity stays on the opaque allocation-free path",
        non_finite_opacity.count == 0
            && non_finite_opacity.applied_radius == 0
            && !non_finite_opacity.private_api_initialized
            && window.hasShadow()
            && window.isOpaque(),
        format!(
            "{non_finite_opacity:?}, window opaque {}",
            window.isOpaque()
        ),
    );
    {
        let settings = mt_gpu::settings_store::shared();
        let mut settings = settings.borrow_mut();
        settings.set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
        settings.set(mt_core::Field::BackgroundBlur, &mt_core::Value::Int(32));
    }
    // Apple posts accessibility display changes on NSWorkspace's dedicated notification
    // centre, not NSNotificationCenter.default. Posting the real notification here proves
    // the live path re-reads all three background inputs without an explicit sync call.
    let workspace = NSWorkspace::sharedWorkspace();
    unsafe {
        workspace.notificationCenter().postNotificationName_object(
            NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
            Some(workspace.as_ref()),
        );
    }
    let subtle = mt_shell::window_background::backdrop_snapshot(&window);
    let subtle_ok = if subtle.reduce_transparency {
        subtle.count == 0 && subtle.applied_radius == 0 && window.hasShadow() && window.isOpaque()
    } else if subtle.applied_radius == 32 {
        subtle.count == 0
            && subtle.private_api_initialized
            && !window.hasShadow()
            && !window.isOpaque()
    } else {
        subtle.count == 1
            && !window.hasShadow()
            && subtle.alpha == Some(1.0)
            && subtle.material == Some(objc2_app_kit::NSVisualEffectMaterial::UnderWindowBackground)
            && subtle.blending_mode == Some(objc2_app_kit::NSVisualEffectBlendingMode::BehindWindow)
            && subtle.state == Some(objc2_app_kit::NSVisualEffectState::Active)
    };
    expect(
        "the blur setting reaches the WindowServer or its semantic fallback",
        subtle_ok,
        format!("{subtle:?}, window opaque {}", window.isOpaque()),
    );
    {
        let settings = mt_gpu::settings_store::shared();
        settings
            .borrow_mut()
            .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(1.0));
    }
    mt_shell::window_background::sync(&window);
    let hidden_by_opaque = mt_shell::window_background::backdrop_snapshot(&window);
    expect(
        "a fully opaque surface releases even an enabled backdrop",
        hidden_by_opaque.count == 0
            && hidden_by_opaque.applied_radius == 0
            && window.hasShadow()
            && window.isOpaque(),
        format!("{hidden_by_opaque:?}, window opaque {}", window.isOpaque()),
    );
    {
        let settings = mt_gpu::settings_store::shared();
        let mut settings = settings.borrow_mut();
        settings.set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
        settings.set(mt_core::Field::BackgroundBlur, &mt_core::Value::Int(48));
    }
    mt_shell::window_background::sync(&window);
    let reenabled = mt_shell::window_background::backdrop_snapshot(&window);
    let reenabled_ok = if reenabled.reduce_transparency {
        reenabled.count == 0
            && reenabled.applied_radius == 0
            && window.hasShadow()
            && window.isOpaque()
    } else {
        (reenabled.applied_radius == 48 || reenabled.count == 1) && !window.hasShadow()
    };
    expect(
        "blur can be enabled again after the zero-radius transition",
        reenabled_ok,
        format!("{reenabled:?}, window opaque {}", window.isOpaque()),
    );
    {
        let settings = mt_gpu::settings_store::shared();
        settings
            .borrow_mut()
            .set(mt_core::Field::BackgroundBlur, &mt_core::Value::Int(0));
    }
    mt_shell::window_background::sync(&window);
    let off = mt_shell::window_background::backdrop_snapshot(&window);
    expect(
        "turning blur off releases the compositor backdrop",
        off.count == 0 && off.applied_radius == 0 && window.hasShadow(),
        format!("{off:?}"),
    );
    {
        let settings = mt_gpu::settings_store::shared();
        let mut settings = settings.borrow_mut();
        settings.set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(1.0));
        settings.set(mt_core::Field::BackgroundBlur, &mt_core::Value::Int(0));
    }
    mt_shell::window_background::sync(&window);

    // The context-menu action moves the content view *out* of the window into a detached split.
    context.performActionForItemAtIndex(3);
    pump(0.6);
    expect(
        "the first split leaves the boundary clean",
        guard_failures() == 0,
        format!("{} guard failures (want 0)", guard_failures()),
    );
    expect(
        "the first split produced two panes",
        panes(&window).len() == 2,
        format!("{} panes (want 2)", panes(&window).len()),
    );
    let after_split_backdrop = mt_shell::window_background::backdrop_snapshot(&window);
    expect(
        "splitting preserves the one stable window container",
        after_split_backdrop.installed && after_split_backdrop.count == 0,
        format!("{after_split_backdrop:?}"),
    );

    // R9f-11: the real split, the real menu-owned chords, and AppKit's actual divider.
    // Unit tests previously stopped at `divider_move`/`equalize_moves` arithmetic.
    let split = mt_shell::window_background::pane_root(&window)
        .and_then(|content| content.downcast::<NSSplitView>().ok())
        .expect("the first split did not install an NSSplitView");
    for pane in panes(&window) {
        pane.force_active_for_test();
    }
    let before_resize = divider_position(&split).expect("the split has no divider");
    let submitted_before: Vec<u64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().submitted_frames)
        .collect();
    let both = NSEventModifierFlags::Control | NSEventModifierFlags::Command;
    let resized = send_menu_chord(&app, &window, "\u{f703}", 124, both);
    let immediate = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot())
        .collect::<Vec<_>>();
    let presented_in_action = immediate.len() == submitted_before.len()
        && immediate
            .iter()
            .zip(&submitted_before)
            .all(|(after, before)| after.submitted_frames > *before);
    let sizes_match = immediate.iter().all(|snapshot| {
        (snapshot.drawable_pixels[0] - snapshot.bounds_points[0] * snapshot.backing_scale).abs()
            < 0.5
            && (snapshot.drawable_pixels[1] - snapshot.bounds_points[1] * snapshot.backing_scale)
                .abs()
                < 0.5
    });
    let ticks_after_action: Vec<u64> = immediate
        .iter()
        .map(|snapshot| snapshot.display_ticks)
        .collect();
    let reflow_settling = immediate.iter().any(|snapshot| snapshot.reflow_settling);
    pump(0.5);
    let after_resize = divider_position(&split).expect("the resized split lost its divider");
    expect(
        "⌃⌘→ moves the real divider by ten points",
        resized && (after_resize - before_resize - 10.0).abs() < 0.5,
        format!("claimed={resized}, {before_resize:.1} → {after_resize:.1}"),
    );
    expect(
        "divider resize presents matching pane textures before the action returns",
        presented_in_action && sizes_match,
        format!(
            "submitted before {submitted_before:?}, immediate {:?}, sizes_match={sizes_match}",
            immediate
                .iter()
                .map(|snapshot| snapshot.submitted_frames)
                .collect::<Vec<_>>()
        ),
    );
    expect(
        "keyboard divider resize preserves the reflow settle",
        reflow_settling,
        format!(
            "reflow_settling={:?}",
            immediate
                .iter()
                .map(|s| s.reflow_settling)
                .collect::<Vec<_>>()
        ),
    );
    let ticks_after_pump: Vec<u64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().display_ticks)
        .collect();
    expect(
        "divider resize restores every display link",
        ticks_after_pump
            .iter()
            .zip(&ticks_after_action)
            .all(|(after, before)| after > before),
        format!("ticks {ticks_after_action:?} → {ticks_after_pump:?}"),
    );
    let submitted_before_equalize: Vec<u64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().submitted_frames)
        .collect();
    let equalized = send_menu_chord(&app, &window, "=", 24, both);
    let immediate_equalize = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot())
        .collect::<Vec<_>>();
    let equalize_presented = immediate_equalize
        .iter()
        .zip(&submitted_before_equalize)
        .all(|(after, before)| after.submitted_frames > *before);
    let equalize_settling = immediate_equalize
        .iter()
        .any(|snapshot| snapshot.reflow_settling);
    let equalize_sizes_match = immediate_equalize.iter().all(|snapshot| {
        (snapshot.drawable_pixels[0] - snapshot.bounds_points[0] * snapshot.backing_scale).abs()
            < 0.5
            && (snapshot.drawable_pixels[1] - snapshot.bounds_points[1] * snapshot.backing_scale)
                .abs()
                < 0.5
    });
    pump(0.5);
    let after_equalize = divider_position(&split).expect("the equalized split lost its divider");
    expect(
        "⌃⌘= equalizes without scaling and preserves the reflow settle",
        equalized
            && (after_equalize - before_resize).abs() < 0.5
            && equalize_presented
            && equalize_settling
            && equalize_sizes_match,
        format!(
            "claimed={equalized}, {after_equalize:.1} vs even {before_resize:.1}, \
             presented={equalize_presented}, settling={equalize_settling}, \
             sizes_match={equalize_sizes_match}"
        ),
    );

    // Restoring a maximized pane changes every split before the requested divider can
    // move. The restore and nudge must still be one compositor transaction; otherwise the
    // old scaling flash survives only in this easy-to-miss state transition. The renderer
    // must remain free to animate the resulting text reflow.
    let first_pane = panes(&window)
        .into_iter()
        .next()
        .expect("the split lost its first pane");
    window.makeFirstResponder(Some(&*first_pane));
    let maximized = send_menu_chord(
        &app,
        &window,
        "\r",
        36,
        NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
    );
    pump(0.5);
    let maximized_position = divider_position(&split).expect("maximize lost the divider");
    let no_axis_resize = send_menu_chord(&app, &window, "\u{f700}", 126, both);
    let after_no_axis = divider_position(&split).expect("no-axis resize lost the divider");
    expect(
        "a resize arrow with no matching split axis leaves maximize intact",
        maximized && no_axis_resize && (after_no_axis - maximized_position).abs() < 0.5,
        format!(
            "maximized={maximized}, claimed={no_axis_resize}, \
             divider {maximized_position:.1} → {after_no_axis:.1}"
        ),
    );
    for pane in panes(&window) {
        pane.force_active_for_test();
    }
    let submitted_before_restore: Vec<u64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().submitted_frames)
        .collect();
    let resized_from_maximized = send_menu_chord(&app, &window, "\u{f703}", 124, both);
    let restored = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot())
        .collect::<Vec<_>>();
    let restored_presented = restored
        .iter()
        .zip(&submitted_before_restore)
        .all(|(after, before)| after.submitted_frames > *before);
    let restored_settling = restored.iter().any(|snapshot| snapshot.reflow_settling);
    let restored_sizes_match = restored.iter().all(|snapshot| {
        (snapshot.drawable_pixels[0] - snapshot.bounds_points[0] * snapshot.backing_scale).abs()
            < 0.5
            && (snapshot.drawable_pixels[1] - snapshot.bounds_points[1] * snapshot.backing_scale)
                .abs()
                < 0.5
    });
    let restored_position = divider_position(&split).expect("restore lost the divider");
    expect(
        "resize from a maximized pane restores and nudges in one transaction",
        maximized
            && resized_from_maximized
            && (restored_position - before_resize - 10.0).abs() < 0.5
            && restored_presented
            && restored_settling
            && restored_sizes_match,
        format!(
            "maximized={maximized}, resized={resized_from_maximized}, \
             position={restored_position:.1}, presented={restored_presented}, \
             settling={restored_settling}, sizes_match={restored_sizes_match}"
        ),
    );
    let _ = send_menu_chord(&app, &window, "=", 24, both);
    pump(0.3);
    let submitted_before_noop: Vec<u64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().submitted_frames)
        .collect();
    let noop_equalize = send_menu_chord(&app, &window, "=", 24, both);
    let submitted_after_noop: Vec<u64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().submitted_frames)
        .collect();
    expect(
        "equalizing an already even layout is a render no-op",
        noop_equalize && submitted_after_noop == submitted_before_noop,
        format!(
            "claimed={noop_equalize}, frames {submitted_before_noop:?} → {submitted_after_noop:?}"
        ),
    );

    // ⇧⌘D #2 — a split on the other axis, nested inside a parent that is *already* in
    // the window, so the two panes move in rather than out. The other half of the same
    // surgery and the mixed tree real users build.
    let before = guard_failures();
    if let Some(second) = panes(&window).last() {
        let _: () = unsafe { msg_send![&**second, splitDown: std::ptr::null::<AnyObject>()] };
    }
    pump(0.6);
    expect(
        "the nested split leaves the boundary clean",
        guard_failures() == before,
        format!("{} new guard failures (want 0)", guard_failures() - before),
    );
    expect(
        "the nested split produced three panes",
        panes(&window).len() == 3,
        format!("{} panes (want 3)", panes(&window).len()),
    );
    let pane_headers: Vec<f64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().chrome_top_pixels)
        .collect();
    let window_header = mt_shell::window_background::tab_header_snapshot(&window);
    let expected_header =
        f64::from(window_header.band_height_milli as i32) / 1_000.0 * window.backingScaleFactor();
    let visible_headers = pane_headers.iter().filter(|height| **height > 0.5).count();
    expect(
        "top panes reserve the window-owned header substrate",
        visible_headers == 2
            && pane_headers
                .iter()
                .filter(|height| **height > 0.5)
                .all(|height| (*height - expected_header).abs() < 1e-6),
        format!("pane header heights {pane_headers:?} (want two top owners and one lower pane)"),
    );
    let header_control_owners = panes(&window)
        .iter()
        .filter(|pane| pane.resize_snapshot().header_controls_visible)
        .count();
    expect(
        "the split tree leaves one window-owned header for tabs and Settings",
        header_control_owners == 0
            && window_header.installed
            && window_header.count == 1
            && !window_header.native_bar_visible,
        format!(
            "{header_control_owners} panes own header controls, window header {window_header:?}"
        ),
    );

    for pane in panes(&window) {
        pane.force_active_for_test();
    }
    let before_vertical_nudge: Vec<u64> = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot().submitted_frames)
        .collect();
    // Three ten-point steps guarantee at least one row boundary is crossed regardless of
    // the initial fractional divider position and current font metrics.
    let resized_down = (0..3).all(|_| send_menu_chord(&app, &window, "\u{f701}", 125, both));
    let after_vertical_nudge = panes(&window)
        .iter()
        .map(|pane| pane.resize_snapshot())
        .collect::<Vec<_>>();
    let newly_presented = after_vertical_nudge
        .iter()
        .zip(&before_vertical_nudge)
        .filter(|(after, before)| after.submitted_frames > **before)
        .count();
    let vertical_sizes_match = after_vertical_nudge.iter().all(|snapshot| {
        (snapshot.drawable_pixels[0] - snapshot.bounds_points[0] * snapshot.backing_scale).abs()
            < 0.5
            && (snapshot.drawable_pixels[1] - snapshot.bounds_points[1] * snapshot.backing_scale)
                .abs()
                < 0.5
    });
    let horizontal_reflow_landed = after_vertical_nudge
        .iter()
        .all(|snapshot| !snapshot.reflow_settling);
    expect(
        "⌃⌘↓ presents a horizontal split without scaling or reflow",
        resized_down && newly_presented == 2 && vertical_sizes_match && horizontal_reflow_landed,
        format!(
            "claimed={resized_down}, newly presented {newly_presented}, \
             sizes_match={vertical_sizes_match}, no settle={horizontal_reflow_landed}"
        ),
    );
    pump(0.3);

    // A pane that is not a drop target fails silently — the drag just shows a no-entry
    // cursor over that half of the window, and nothing anywhere reports it. Registration
    // happens in `TerminalView::new`, and a split builds its new pane through the same
    // constructor, but "the same constructor" is exactly what a refactor changes quietly.
    let accepting = panes_accepting_files(&window);
    expect(
        "every pane in the split tree accepts a file drag",
        accepting == 3,
        format!("{accepting} of {} panes registered", panes(&window).len()),
    );

    // Every pane owns its own layer and presentation clock. A split repeatedly moves the
    // original pane through AppKit's hierarchy and constructs two more; all three must
    // still own exactly one workspace observer after that surgery.
    let panes_before_wake = panes(&window);
    let lifecycle_before_wake: Vec<_> = panes_before_wake
        .iter()
        .map(|pane| pane.display_link_lifecycle_for_test())
        .collect();
    let ticks_before_wake: Vec<_> = panes_before_wake
        .iter()
        .map(|pane| pane.resize_snapshot().display_ticks)
        .collect();
    unsafe {
        workspace
            .notificationCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
    }
    pump(0.6);
    let panes_after_wake = panes(&window);
    let lifecycle_after_wake: Vec<_> = panes_after_wake
        .iter()
        .map(|pane| pane.display_link_lifecycle_for_test())
        .collect();
    let ticks_after_wake: Vec<_> = panes_after_wake
        .iter()
        .map(|pane| pane.resize_snapshot().display_ticks)
        .collect();
    let every_split_pane_rebound_once = lifecycle_before_wake
        .iter()
        .zip(&lifecycle_after_wake)
        .zip(ticks_before_wake.iter().zip(&ticks_after_wake))
        .all(|((before, after), (ticks_before, ticks_after))| {
            before.0.is_some()
                && after.0.is_some()
                && exactly_one_delivery(before.1, after.1)
                && exactly_one_delivery(before.3, after.3)
                && ticks_after > ticks_before
        });
    expect(
        "every pane retains exactly one wake observer after nested splits",
        panes_before_wake.len() == 3
            && panes_after_wake.len() == 3
            && every_split_pane_rebound_once,
        format!(
            "lifecycle {lifecycle_before_wake:?} -> {lifecycle_after_wake:?}, \
             ticks {ticks_before_wake:?} -> {ticks_after_wake:?}"
        ),
    );

    // ⌘W on a pane that is not the whole window: the tree collapses back the other way,
    // which is the geometry change that used to stretch the surviving pane's last frame.
    let before = guard_failures();
    let closing_pane = panes(&window)
        .last()
        .cloned()
        .expect("nested split has no pane to close");
    let _: () = unsafe { msg_send![&*closing_pane, performClose: std::ptr::null::<AnyObject>()] };
    pump(0.6);
    expect(
        "closing a pane leaves the boundary clean",
        guard_failures() == before,
        format!("{} new guard failures (want 0)", guard_failures() - before),
    );
    expect(
        "closing a pane left two",
        panes(&window).len() == 2,
        format!("{} panes (want 2)", panes(&window).len()),
    );

    let closed_before_wake = closing_pane.display_link_lifecycle_for_test();
    let survivors_before_wake = panes(&window);
    let survivor_lifecycle_before: Vec<_> = survivors_before_wake
        .iter()
        .map(|pane| pane.display_link_lifecycle_for_test())
        .collect();
    unsafe {
        workspace
            .notificationCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
    }
    pump(0.2);
    let closed_after_wake = closing_pane.display_link_lifecycle_for_test();
    let survivor_lifecycle_after: Vec<_> = panes(&window)
        .iter()
        .map(|pane| pane.display_link_lifecycle_for_test())
        .collect();
    let survivors_rebound_once = survivor_lifecycle_before
        .iter()
        .zip(&survivor_lifecycle_after)
        .all(|(before, after)| {
            before.0.is_some()
                && after.0.is_some()
                && exactly_one_delivery(before.1, after.1)
                && exactly_one_delivery(before.3, after.3)
        });
    expect(
        "closing a pane removes its wake observer but preserves the survivors",
        closed_before_wake.0.is_none()
            && closed_after_wake == closed_before_wake
            && survivors_before_wake.len() == 2
            && survivor_lifecycle_after.len() == 2
            && survivors_rebound_once,
        format!(
            "closed {closed_before_wake:?} -> {closed_after_wake:?}, survivors \
             {survivor_lifecycle_before:?} -> {survivor_lifecycle_after:?}"
        ),
    );

    if problems.is_empty() {
        println!("\npane lifecycle: split, nest and close raised nothing at the ObjC boundary");
    } else {
        eprintln!("\npane lifecycle: {} failed", problems.len());
        for problem in &problems {
            eprintln!("  - {problem}");
        }
        std::process::exit(1);
    }
}
