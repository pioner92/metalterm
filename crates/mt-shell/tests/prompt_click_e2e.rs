//! AppKit acceptance coverage for click-to-move in the live shell input.
//!
//! The lower layers exhaustively test prompt semantics, Unicode hit-testing and PTY
//! payloads. This executable supplies the missing native boundary: a real window and zsh,
//! with real `NSEvent`s offered to the shipped `mouseDown:`/`mouseDragged:`/`mouseUp:`
//! responder selectors. The window is parked offscreen under `Prohibited`, so no event
//! reaches another application and no test UI appears.

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};

use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
};
use objc2_foundation::{MainThreadMarker, NSNotFound, NSPoint, NSRange, NSString};

use common::{Fixture, live_shells, pump, wait_until};
use mt_core::{Field, Settings, ShellSettings, Value};
use mt_gpu::{DRAWABLE_FORMAT, GpuContext};
use mt_shell::TerminalView;
use mt_shell::view::{drain_guard_failures, guard_failures};

fn write_config(root: &Path, dock: bool) -> Result<(), String> {
    let dir = root.join("metalterm");
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let startup = if dock {
        ""
    } else {
        "startup_command = \"PROMPT='$ '; RPROMPT=''; PS2='> '\"\n"
    };
    std::fs::write(
        dir.join("settings.toml"),
        format!("[shell]\ncommand = \"/bin/zsh\"\ninput_dock = {dock}\n{startup}"),
    )
    .map_err(|error| error.to_string())
}

fn scratch_config() -> Result<PathBuf, String> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "metalterm-prompt-click-e2e-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
    Ok(path)
}

fn install_mode(root: &Path, dock: bool) -> Result<(), String> {
    write_config(root, dock)?;
    let settings = Settings::load();
    // The file is the shell-spawn authority. These assertions make a path mistake fail
    // before a fixture silently exercises the wrong surface.
    if settings.get(Field::InputDock) != Value::Bool(dock)
        || settings.get(Field::ShellCommand).as_text() != Some("/bin/zsh")
    {
        return Err(format!("isolated settings did not load dock={dock}"));
    }
    // Keep the renderer's process-wide snapshot coherent with the per-spawn file read.
    mt_gpu::settings_store::replace_for_tests(settings);
    Ok(())
}

fn insert_text(pane: &TerminalView, text: &str) {
    let string = NSString::from_str(text);
    let replacement = NSRange::new(NSNotFound as usize, 0);
    unsafe {
        let _: () = objc2::msg_send![pane, insertText: &*string, replacementRange: replacement];
    }
}

fn mouse_event(
    fixture: &Fixture,
    event_type: NSEventType,
    point: NSPoint,
) -> Result<objc2::rc::Retained<NSEvent>, String> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        event_type,
        point,
        NSEventModifierFlags::empty(),
        0.0,
        fixture.window.windowNumber(),
        None,
        0,
        1,
        0.0,
    )
    .ok_or_else(|| format!("could not create {event_type:?}"))
}

fn send_mouse(fixture: &Fixture, event_type: NSEventType, point: NSPoint) -> Result<(), String> {
    let event = mouse_event(fixture, event_type, point)?;
    // The fixture process has `Prohibited` activation policy so it cannot steal focus from
    // the developer. Such a window cannot become key, and NSApp intentionally consumes its
    // first synthetic click as activation. Offer the real NSEvent to the exact responder
    // selector AppKit resolved for this shipped view; this is also how the existing window
    // E2E keeps native callbacks deterministic without touching another application.
    let pane: &objc2_app_kit::NSView = &fixture.pane;
    unsafe {
        match event_type {
            NSEventType::LeftMouseDown => {
                let _: () = objc2::msg_send![pane, mouseDown: &*event];
            }
            NSEventType::LeftMouseDragged => {
                let _: () = objc2::msg_send![pane, mouseDragged: &*event];
            }
            NSEventType::LeftMouseUp => {
                let _: () = objc2::msg_send![pane, mouseUp: &*event];
            }
            _ => return Err(format!("unsupported mouse event {event_type:?}")),
        }
    }
    Ok(())
}

fn wait_for_point(
    pane: &TerminalView,
    current: usize,
    target: usize,
) -> Result<(NSPoint, bool), String> {
    let mut point = None;
    if !wait_until(3.0, || {
        point = pane.prompt_click_point_for_test(current, target);
        point.is_some()
    }) {
        return Err(format!(
            "no prompt-click point for current={current}, target={target}; resize={:?}",
            pane.resize_snapshot()
        ));
    }
    point.ok_or_else(|| "prompt-click point disappeared".to_owned())
}

fn wait_for_prompt(pane: &TerminalView, dock: bool) -> Result<(), String> {
    let mut actual = None;
    if wait_until(3.0, || {
        actual = pane.prompt_click_point_for_test(0, 0);
        actual.is_some_and(|(_, actual_dock)| actual_dock == dock)
    }) {
        Ok(())
    } else {
        Err(format!(
            "dock={dock} fixture never resolved on its configured surface; last={actual:?}, state={:?}",
            pane.prompt_click_state_for_test()
        ))
    }
}

fn assert_command(pane: &TerminalView, expected: &str, rejected: &str) -> Result<(), String> {
    if !wait_until(3.0, || pane.buffer_occurrences_for_test(expected) > 0) {
        return Err(format!(
            "shell never produced {expected:?}; expected_count={}, rejected_count={}",
            pane.buffer_occurrences_for_test(expected),
            pane.buffer_occurrences_for_test(rejected)
        ));
    }
    pump(0.1);
    if pane.buffer_occurrences_for_test(rejected) > 0 {
        return Err(format!("shell produced rejected ordering {rejected:?}"));
    }
    Ok(())
}

fn click_moves_cursor(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
    dock: bool,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, if dock { "click-dock" } else { "click-grid" });
    let result = (|| {
        wait_for_prompt(&fixture.pane, dock)?;
        insert_text(&fixture.pane, "echo MT_AC");
        let (point, actual_dock) = wait_for_point(&fixture.pane, 10, 9)?;
        if actual_dock != dock {
            return Err(format!(
                "dock={dock} command resolved on dock={actual_dock}"
            ));
        }
        send_mouse(&fixture, NSEventType::LeftMouseDown, point)?;
        send_mouse(&fixture, NSEventType::LeftMouseUp, point)?;
        insert_text(&fixture.pane, "B\r");
        assert_command(&fixture.pane, "MT_ABC", "MT_ACB")
    })();
    fixture.close();
    result
}

fn mutation_between_press_and_release_cancels(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
    dock: bool,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, if dock { "stale-dock" } else { "stale-grid" });
    let result = (|| {
        wait_for_prompt(&fixture.pane, dock)?;
        insert_text(&fixture.pane, "echo STALE_AC");
        let (point, _) = wait_for_point(&fixture.pane, 13, 12)?;
        send_mouse(&fixture, NSEventType::LeftMouseDown, point)?;
        insert_text(&fixture.pane, "Z");
        let _ = wait_for_point(&fixture.pane, 14, 12)?;
        // Both the Dock's edit-line revision and the grid's recomputed cursor offset must
        // invalidate the mouse-down witness before this release can write cursor keys.
        send_mouse(&fixture, NSEventType::LeftMouseUp, point)?;
        insert_text(&fixture.pane, "B\r");
        assert_command(&fixture.pane, "STALE_ACZB", "STALE_ACBZ")
    })();
    fixture.close();
    result
}

fn drag_cancels_click(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
    dock: bool,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, if dock { "drag-dock" } else { "drag-grid" });
    let result = (|| {
        wait_for_prompt(&fixture.pane, dock)?;
        insert_text(&fixture.pane, "echo DRAG_AC");
        let (point, _) = wait_for_point(&fixture.pane, 12, 11)?;
        let dragged = NSPoint::new(point.x + 12.0, point.y);
        send_mouse(&fixture, NSEventType::LeftMouseDown, point)?;
        send_mouse(&fixture, NSEventType::LeftMouseDragged, dragged)?;
        send_mouse(&fixture, NSEventType::LeftMouseUp, dragged)?;
        insert_text(&fixture.pane, "B\r");
        assert_command(&fixture.pane, "DRAG_ACB", "DRAG_ABC")
    })();
    fixture.close();
    result
}

fn focus_loss_cancels_click(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "focus-loss-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        insert_text(&fixture.pane, "echo FOCUS_AC");
        let (point, _) = wait_for_point(&fixture.pane, 13, 12)?;
        send_mouse(&fixture, NSEventType::LeftMouseDown, point)?;
        fixture.window.makeFirstResponder(None);
        send_mouse(&fixture, NSEventType::LeftMouseUp, point)?;
        // Direct committed-text setup remains intentionally independent of first-responder
        // routing, so the assertion observes only whether mouse-up leaked a cursor move.
        insert_text(&fixture.pane, "B\r");
        assert_command(&fixture.pane, "FOCUS_ACB", "FOCUS_ABC")
    })();
    fixture.close();
    result
}

fn checked_case(name: &str, body: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let _ = drain_guard_failures();
    let before = guard_failures();
    let outcome = body();
    pump(0.1);
    let raised = guard_failures().saturating_sub(before);
    let details = drain_guard_failures();
    if raised != 0 {
        return Err(format!(
            "{name}: {raised} guarded AppKit callback failure(s): {details:?}"
        ));
    }
    outcome
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("prompt_click_e2e: test");
        }
        return;
    }
    if !Path::new("/bin/zsh").exists() {
        eprintln!("prompt_click_e2e: SKIP: /bin/zsh is unavailable");
        return;
    }

    let root = scratch_config().expect("could not create isolated config");
    // SAFETY: harness=false runs main directly. No thread or AppKit object exists yet,
    // and this process never mutates the environment again.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &root) };
    mt_core::set_shell_settings(ShellSettings::UserConfig);

    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let mut failures = Vec::new();
    for dock in [true, false] {
        if let Err(error) = install_mode(&root, dock) {
            failures.push(format!("dock={dock} setup: {error}"));
            continue;
        }
        for (name, result) in [
            (
                "click",
                checked_case("click", || click_moves_cursor(mtm, &ctx, dock)),
            ),
            (
                "stale release",
                checked_case("stale release", || {
                    mutation_between_press_and_release_cancels(mtm, &ctx, dock)
                }),
            ),
            (
                "drag",
                checked_case("drag", || drag_cancels_click(mtm, &ctx, dock)),
            ),
        ] {
            match result {
                Ok(()) => println!("ok   dock={dock} {name}"),
                Err(error) => failures.push(format!("dock={dock} {name}: {error}")),
            }
        }
    }
    match install_mode(&root, true) {
        Ok(()) => match checked_case("focus loss", || focus_loss_cancels_click(mtm, &ctx)) {
            Ok(()) => println!("ok   dock=true focus loss"),
            Err(error) => failures.push(format!("dock=true focus loss: {error}")),
        },
        Err(error) => failures.push(format!("dock=true focus loss setup: {error}")),
    }

    pump(0.2);
    let shells = live_shells();
    if shells != 0 {
        failures.push(format!("{shells} child shell(s) survived fixture teardown"));
    }
    let _ = std::fs::remove_dir_all(&root);
    if failures.is_empty() {
        println!("prompt_click_e2e: 7/7 passed");
    } else {
        for failure in &failures {
            eprintln!("FAIL {failure}");
        }
        panic!("prompt_click_e2e: {}/7 failed", failures.len());
    }
}
