//! Main-thread AppKit coverage for terminal-window restoration identity and the off path.
//!
//! `harness = false` keeps AppKit on the process main thread. Every window is parked far
//! offscreen under a prohibited activation policy, so the probe cannot take focus.

#[cfg(debug_assertions)]
use objc2::ProtocolType;
#[cfg(debug_assertions)]
use objc2::rc::Retained;
#[cfg(debug_assertions)]
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSUserInterfaceItemIdentification, NSWindow,
    NSWindowOrderingMode, NSWindowRestoration, NSWindowStyleMask, NSWindowTabbingMode,
};
#[cfg(debug_assertions)]
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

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
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("window_restoration: test");
        }
        return;
    }

    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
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

    first.close();
    second.close();
    historical.close();
    added_tab.close();
    off.close();
    NSWindow::removeFrameUsingName(&historical_name, mtm);
    if failures.is_empty() {
        println!("\nwindow restoration: off, identity, protocol and frame fallback passed");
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
