//! AppKit acceptance coverage for click-to-move and editable selection in live input.
//!
//! The lower layers exhaustively test prompt semantics, Unicode hit-testing and PTY
//! payloads. This executable supplies the missing native boundary: a real window and zsh,
//! with real `NSEvent`s offered to the shipped `mouseDown:`/`mouseDragged:`/`mouseUp:`
//! responder selectors. The window is parked offscreen under `Prohibited`, so no event
//! reaches another application and no test UI appears.

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};

use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSWindow, NSWindowOrderingMode,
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
    mouse_event_with_clicks(fixture, event_type, point, 1)
}

fn mouse_event_with_clicks(
    fixture: &Fixture,
    event_type: NSEventType,
    point: NSPoint,
    click_count: isize,
) -> Result<objc2::rc::Retained<NSEvent>, String> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        event_type,
        point,
        NSEventModifierFlags::empty(),
        0.0,
        fixture.window.windowNumber(),
        None,
        0,
        click_count,
        0.0,
    )
    .ok_or_else(|| format!("could not create {event_type:?}"))
}

fn send_mouse(fixture: &Fixture, event_type: NSEventType, point: NSPoint) -> Result<(), String> {
    let event = mouse_event(fixture, event_type, point)?;
    send_mouse_event(fixture, event_type, &event)
}

fn send_mouse_with_clicks(
    fixture: &Fixture,
    event_type: NSEventType,
    point: NSPoint,
    click_count: isize,
) -> Result<(), String> {
    let event = mouse_event_with_clicks(fixture, event_type, point, click_count)?;
    send_mouse_event(fixture, event_type, &event)
}

fn send_mouse_event(
    fixture: &Fixture,
    event_type: NSEventType,
    event: &NSEvent,
) -> Result<(), String> {
    // The fixture process has `Prohibited` activation policy so it cannot steal focus from
    // the developer. Such a window cannot become key, and NSApp intentionally consumes its
    // first synthetic click as activation. Offer the real NSEvent to the exact responder
    // selector AppKit resolved for this shipped view; this is also how the existing window
    // E2E keeps native callbacks deterministic without touching another application.
    let pane: &objc2_app_kit::NSView = &fixture.pane;
    unsafe {
        match event_type {
            NSEventType::LeftMouseDown => {
                let _: () = objc2::msg_send![pane, mouseDown: event];
            }
            NSEventType::LeftMouseDragged => {
                let _: () = objc2::msg_send![pane, mouseDragged: event];
            }
            NSEventType::LeftMouseUp => {
                let _: () = objc2::msg_send![pane, mouseUp: event];
            }
            _ => return Err(format!("unsupported mouse event {event_type:?}")),
        }
    }
    Ok(())
}

fn send_key_down(
    fixture: &Fixture,
    key_code: u16,
    characters: &str,
    flags: NSEventModifierFlags,
) -> Result<(), String> {
    send_key_down_repeated(fixture, key_code, characters, flags, false)
}

fn send_key_down_repeated(
    fixture: &Fixture,
    key_code: u16,
    characters: &str,
    flags: NSEventModifierFlags,
    repeated: bool,
) -> Result<(), String> {
    send_key_down_to(
        &fixture.pane,
        &fixture.window,
        key_code,
        characters,
        flags,
        repeated,
    )
}

fn send_key_down_to(
    pane: &TerminalView,
    window: &NSWindow,
    key_code: u16,
    characters: &str,
    flags: NSEventModifierFlags,
    repeated: bool,
) -> Result<(), String> {
    let text = NSString::from_str(characters);
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        flags,
        0.0,
        window.windowNumber(),
        None,
        &text,
        &text,
        repeated,
        key_code,
    )
    .ok_or_else(|| "could not create key-down event".to_owned())?;
    let pane: &objc2_app_kit::NSView = pane;
    unsafe {
        if flags.contains(NSEventModifierFlags::Command) {
            let claimed: bool = objc2::msg_send![pane, performKeyEquivalent: &*event];
            if claimed {
                return Ok(());
            }
        }
        let _: () = objc2::msg_send![pane, keyDown: &*event];
    }
    Ok(())
}

fn drag_select(
    fixture: &Fixture,
    current: usize,
    anchor: usize,
    active: usize,
    expected: &str,
) -> Result<(), String> {
    // Pointer selection speaks caret boundaries. Preserve the old helper contract — its
    // anchor/active arguments name inclusive characters — while aiming the real AppKit
    // events at the half-open boundaries surrounding them.
    let (start_boundary, end_boundary) = if anchor <= active {
        (anchor, active.saturating_add(1))
    } else {
        (anchor.saturating_add(1), active)
    };
    let (start, _) = wait_for_point(&fixture.pane, current, start_boundary)?;
    let (end, _) = wait_for_point(&fixture.pane, current, end_boundary)?;
    send_mouse(fixture, NSEventType::LeftMouseDown, start)?;
    send_mouse(fixture, NSEventType::LeftMouseDragged, end)?;
    send_mouse(fixture, NSEventType::LeftMouseUp, end)?;
    if !wait_until(3.0, || {
        fixture.pane.selected_text_for_test().as_deref() == Some(expected)
    }) {
        return Err(format!(
            "drag {anchor}..{active} selected {:?} instead of {expected:?}",
            fixture.pane.selected_text_for_test()
        ));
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

fn drag_selection_then_delete(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
    dock: bool,
    key_code: u16,
    characters: &str,
    fixture_name: &str,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, fixture_name);
    let result = (|| {
        wait_for_prompt(&fixture.pane, dock)?;
        insert_text(&fixture.pane, "echo SELECT_ABCDE");
        // Character indices 13..16 are BCD. Both points cross the production hit-test;
        // the real mouse selectors create the selection before a real Backspace enters
        // `keyDown:`. In the grid control the same visual selection remains copy-only.
        let (mut start, actual_dock) = wait_for_point(&fixture.pane, 17, 13)?;
        let (mut end, _) = wait_for_point(&fixture.pane, 17, if dock { 16 } else { 15 })?;
        if !dock {
            // The dock is boundary-based; the terminal grid intentionally remains
            // inclusive-cell selection and needs points inside the two endpoint cells.
            start.x += 2.0;
            end.x += 2.0;
        }
        if actual_dock != dock {
            return Err(format!(
                "dock={dock} selection resolved on dock={actual_dock}"
            ));
        }
        send_mouse(&fixture, NSEventType::LeftMouseDown, start)?;
        send_mouse(&fixture, NSEventType::LeftMouseDragged, end)?;
        send_mouse(&fixture, NSEventType::LeftMouseUp, end)?;
        let selected = fixture.pane.selected_text_for_test();
        if selected.as_deref() != Some("BCD") {
            return Err(format!(
                "dock={dock} drag selected {selected:?} instead of BCD"
            ));
        }
        send_key_down(
            &fixture,
            key_code,
            characters,
            NSEventModifierFlags::empty(),
        )?;
        insert_text(&fixture.pane, "\r");
        if dock {
            assert_command(&fixture.pane, "SELECT_AE", "SELECT_ABCD")
        } else if key_code == 0x75 {
            assert_command(&fixture.pane, "SELECT_ABCDE", "SELECT_AE")
        } else {
            assert_command(&fixture.pane, "SELECT_ABCD", "SELECT_AE")
        }
    })();
    fixture.close();
    result
}

fn blank_tail_drag_selects_text_and_syncs_the_active_edge(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "blank-tail-selection-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        let command = "echo BLANK_ABCDE";
        insert_text(&fixture.pane, command);
        let len = command.chars().count();
        let (eol, actual_dock) = wait_for_point(&fixture.pane, len, len)?;
        let (previous, _) = wait_for_point(&fixture.pane, len, len - 1)?;
        if !actual_dock {
            return Err("blank-tail test resolved on the terminal grid".to_owned());
        }
        let mut blank_tail = eol;
        blank_tail.x += (eol.x - previous.x).abs().max(1.0) * 5.0;
        let (head, _) = wait_for_point(&fixture.pane, len, len - 3)?;
        send_mouse(&fixture, NSEventType::LeftMouseDown, blank_tail)?;
        send_mouse(&fixture, NSEventType::LeftMouseDragged, head)?;
        send_mouse(&fixture, NSEventType::LeftMouseUp, head)?;
        if !wait_until(3.0, || {
            fixture.pane.selected_text_for_test().as_deref() == Some("CDE")
        }) {
            return Err(format!(
                "blank-tail drag selected {:?} instead of CDE",
                fixture.pane.selected_text_for_test()
            ));
        }
        // Mouse-up must move the real ZLE cursor to the active (left) edge exactly once.
        // A following ordinary insertion proves ordering without using a test-only cursor.
        insert_text(&fixture.pane, "X\r");
        assert_command(&fixture.pane, "BLANK_ABXCDE", "BLANK_ABCDEX")
    })();
    fixture.close();
    result
}

fn multi_click_syncs_the_caret_to_the_right_edge(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "multi-click-caret-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        // The selected word must not already end at the shell cursor: an EOL-only
        // assertion also passed when mouse-up never synchronized the caret at all.
        let word_command = "echo EDGE WORD TAIL";
        insert_text(&fixture.pane, word_command);
        let len = word_command.chars().count();
        let word_start = "echo EDGE ".chars().count();
        let (mut word, _) = wait_for_point(&fixture.pane, len, word_start)?;
        let (next, _) = wait_for_point(&fixture.pane, len, word_start + 1)?;
        word.x += (next.x - word.x).abs() * 0.25;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseDown, word, 2)?;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseUp, word, 2)?;
        if fixture.pane.selected_text_for_test().as_deref() != Some("WORD") {
            return Err(format!(
                "double click selected {:?} instead of WORD",
                fixture.pane.selected_text_for_test()
            ));
        }
        insert_text(&fixture.pane, "X\r");
        assert_command(&fixture.pane, "EDGE WORDX TAIL", "EDGE WORD TAILX")?;
        wait_for_prompt(&fixture.pane, true)?;

        let line_command = "echo LINE_EDGE";
        insert_text(&fixture.pane, line_command);
        let len = line_command.chars().count();
        let (line, _) = wait_for_point(&fixture.pane, len, 2)?;
        send_mouse(&fixture, NSEventType::LeftMouseDown, line)?;
        send_mouse(&fixture, NSEventType::LeftMouseUp, line)?;
        let (line, _) = wait_for_point(&fixture.pane, 2, 2)?;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseDown, line, 3)?;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseUp, line, 3)?;
        if fixture.pane.selected_text_for_test().as_deref() != Some(line_command) {
            return Err(format!(
                "triple click selected {:?} instead of the whole line",
                fixture.pane.selected_text_for_test()
            ));
        }
        insert_text(&fixture.pane, "X\r");
        assert_command(&fixture.pane, "LINE_EDGEX", "ecXho LINE_EDGE")
    })();
    fixture.close();
    result
}

fn stale_dock_press_cannot_select_a_replacement_report(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "stale-dock-press");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        let command = "echo STALE_A";
        insert_text(&fixture.pane, command);
        let len = command.chars().count();
        let (start, _) = wait_for_point(&fixture.pane, len, len)?;
        send_mouse(&fixture, NSEventType::LeftMouseDown, start)?;
        // A pending keyboard or shell edit can become authoritative after mouse-down
        // but before the drag threshold is crossed. Its indices belong to a new line.
        insert_text(&fixture.pane, "B");
        let (end, _) = wait_for_point(&fixture.pane, len + 1, 0)?;
        send_mouse(&fixture, NSEventType::LeftMouseDragged, end)?;
        send_mouse(&fixture, NSEventType::LeftMouseUp, end)?;
        if fixture.pane.selected_text_for_test().is_some() {
            return Err("a stale dock press selected text from the replacement report".to_owned());
        }
        insert_text(&fixture.pane, "X\r");
        assert_command(&fixture.pane, "STALE_ABX", "Xecho STALE_AB")
    })();
    fixture.close();
    result
}

fn keyboard_selection_then_backspace(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "keyboard-selection-delete-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        insert_text(&fixture.pane, "echo KEY_ABCDE");
        // Selection starts from the shell-authoritative caret, so wait until the committed
        // text has reached OSC 7784 rather than arming against the preceding empty report.
        let _ = wait_for_point(&fixture.pane, 14, 14)?;
        for expected in ["E", "DE", "CDE"] {
            send_key_down(&fixture, 0x7b, "\u{f702}", NSEventModifierFlags::Shift)?;
            if !wait_until(3.0, || {
                fixture.pane.selected_text_for_test().as_deref() == Some(expected)
            }) {
                return Err(format!(
                    "Shift+Left selected {:?} instead of {expected}",
                    fixture.pane.selected_text_for_test()
                ));
            }
        }
        send_key_down(&fixture, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        insert_text(&fixture.pane, "\r");
        assert_command(&fixture.pane, "KEY_AB", "KEY_ABCDE")
    })();
    fixture.close();
    result
}

fn reverse_drag_then_backspace(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "reverse-selection-delete-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        let command = "echo REVERSE_ABCDE";
        insert_text(&fixture.pane, command);
        let len = command.chars().count();
        drag_select(&fixture, len, len - 2, len - 4, "BCD")?;
        send_key_down(&fixture, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        insert_text(&fixture.pane, "\r");
        assert_command(&fixture.pane, "REVERSE_AE", "REVERSE_ABCDE")
    })();
    fixture.close();
    result
}

fn repeated_backspace_continues_after_selection(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "selection-repeat-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        let command = "echo REPEAT_ABCDE";
        insert_text(&fixture.pane, command);
        let len = command.chars().count();
        drag_select(&fixture, len, len - 4, len - 2, "BCD")?;
        send_key_down(&fixture, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        send_key_down_repeated(&fixture, 0x33, "\x7f", NSEventModifierFlags::empty(), true)?;
        insert_text(&fixture.pane, "\r");
        assert_command(&fixture.pane, "REPEAT_E", "REPEAT_AE")
    })();
    fixture.close();
    result
}

fn modified_backspace_deletes_selection(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "selection-modifiers-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        let cases = [
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Option,
            NSEventModifierFlags::Control,
            NSEventModifierFlags::Command,
            NSEventModifierFlags::Shift | NSEventModifierFlags::Option,
        ];
        for (index, flags) in cases.into_iter().enumerate() {
            let command = format!("echo MOD{index}_ABCDE");
            insert_text(&fixture.pane, &command);
            let len = command.chars().count();
            drag_select(&fixture, len, len - 4, len - 2, "BCD")?;
            send_key_down(&fixture, 0x33, "\x7f", flags)?;
            insert_text(&fixture.pane, "\r");
            assert_command(
                &fixture.pane,
                &format!("MOD{index}_AE"),
                &format!("MOD{index}_ABCDE"),
            )?;
            wait_for_prompt(&fixture.pane, true)?;
        }
        Ok(())
    })();
    fixture.close();
    result
}

fn word_and_line_selection_delete(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "selection-grains-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        let word_command = "echo WORD TAIL";
        insert_text(&fixture.pane, word_command);
        let (mut word, _) = wait_for_point(
            &fixture.pane,
            word_command.chars().count(),
            "echo W".chars().count(),
        )?;
        word.x += 2.0;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseDown, word, 2)?;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseUp, word, 2)?;
        if fixture.pane.selected_text_for_test().as_deref() != Some("WORD") {
            return Err(format!(
                "double click selected {:?} instead of WORD",
                fixture.pane.selected_text_for_test()
            ));
        }
        send_key_down(&fixture, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        insert_text(&fixture.pane, "\r");
        assert_command(&fixture.pane, "TAIL", "WORD TAIL")?;
        wait_for_prompt(&fixture.pane, true)?;

        let line_command = "echo WHOLE_BAD";
        insert_text(&fixture.pane, line_command);
        let (mut line, _) = wait_for_point(
            &fixture.pane,
            line_command.chars().count(),
            "echo W".chars().count(),
        )?;
        line.x += 2.0;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseDown, line, 3)?;
        send_mouse_with_clicks(&fixture, NSEventType::LeftMouseUp, line, 3)?;
        if fixture.pane.selected_text_for_test().as_deref() != Some(line_command) {
            return Err(format!(
                "triple click selected {:?} instead of the complete line",
                fixture.pane.selected_text_for_test()
            ));
        }
        send_key_down(&fixture, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        insert_text(&fixture.pane, "echo WHOLE_OK\r");
        assert_command(&fixture.pane, "WHOLE_OK", "WHOLE_BAD")
    })();
    fixture.close();
    result
}

fn split_pane_keeps_selection_local(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let fixture = Fixture::new(mtm, ctx, "selection-pane-locality-dock");
    let result = (|| {
        wait_for_prompt(&fixture.pane, true)?;
        let left_command = "echo LEFT_ABCDE";
        insert_text(&fixture.pane, left_command);
        let len = left_command.chars().count();
        drag_select(&fixture, len, len - 4, len - 2, "BCD")?;

        let _: () =
            unsafe { objc2::msg_send![&*fixture.pane, splitRight: std::ptr::null::<AnyObject>()] };
        if !wait_until(3.0, || fixture.panes().len() == 2) {
            return Err(format!("split produced {} pane(s)", fixture.panes().len()));
        }
        let right = fixture
            .panes()
            .into_iter()
            .find(|pane| !std::ptr::eq::<TerminalView>(&**pane, &*fixture.pane))
            .ok_or_else(|| "split did not expose a distinct right pane".to_owned())?;
        wait_for_prompt(&right, true)?;
        fixture.window.makeFirstResponder(Some(&*right));
        insert_text(&right, "echo RIGHT_ABCDE");
        send_key_down_to(
            &right,
            &fixture.window,
            0x33,
            "\x7f",
            NSEventModifierFlags::empty(),
            false,
        )?;
        insert_text(&right, "\r");
        assert_command(&right, "RIGHT_ABCD", "RIGHT_AE")?;
        if fixture.pane.selected_text_for_test().as_deref() != Some("BCD") {
            return Err(format!(
                "input in the right pane changed the left selection to {:?}",
                fixture.pane.selected_text_for_test()
            ));
        }

        fixture.window.makeFirstResponder(Some(&*fixture.pane));
        send_key_down(&fixture, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        insert_text(&fixture.pane, "\r");
        assert_command(&fixture.pane, "LEFT_AE", "LEFT_ABCDE")
    })();
    fixture.close();
    result
}

fn tab_keeps_selection_local(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
) -> Result<(), String> {
    let first = Fixture::new(mtm, ctx, "selection-tab-left-dock");
    let second = Fixture::new(mtm, ctx, "selection-tab-right-dock");
    let result = (|| {
        wait_for_prompt(&first.pane, true)?;
        wait_for_prompt(&second.pane, true)?;
        let first_command = "echo TABLEFT_ABCDE";
        insert_text(&first.pane, first_command);
        let len = first_command.chars().count();
        drag_select(&first, len, len - 4, len - 2, "BCD")?;

        first
            .window
            .addTabbedWindow_ordered(&second.window, NSWindowOrderingMode::Above);
        pump(0.1);
        second.window.makeFirstResponder(Some(&*second.pane));
        insert_text(&second.pane, "echo TABRIGHT_ABCDE");
        send_key_down(&second, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        insert_text(&second.pane, "\r");
        assert_command(&second.pane, "TABRIGHT_ABCD", "TABRIGHT_AE")?;
        if first.pane.selected_text_for_test().as_deref() != Some("BCD") {
            return Err(format!(
                "input in the second tab changed the first selection to {:?}",
                first.pane.selected_text_for_test()
            ));
        }

        first.window.makeFirstResponder(Some(&*first.pane));
        send_key_down(&first, 0x33, "\x7f", NSEventModifierFlags::empty())?;
        insert_text(&first.pane, "\r");
        assert_command(&first.pane, "TABLEFT_AE", "TABLEFT_ABCDE")
    })();
    // A non-selected tab reports itself hidden, but it still owns a live PTY. Close both
    // tab windows explicitly before the generic fixture teardown checks visibility.
    first.window.close();
    second.window.close();
    pump(0.1);
    first.close();
    second.close();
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
            (
                "selection Backspace",
                checked_case("selection Backspace", || {
                    drag_selection_then_delete(
                        mtm,
                        &ctx,
                        dock,
                        0x33,
                        "\x7f",
                        if dock {
                            "selection-backspace-dock"
                        } else {
                            "selection-backspace-grid"
                        },
                    )
                }),
            ),
            (
                "selection Forward Delete",
                checked_case("selection Forward Delete", || {
                    drag_selection_then_delete(
                        mtm,
                        &ctx,
                        dock,
                        0x75,
                        "\u{f728}",
                        if dock {
                            "selection-forward-delete-dock"
                        } else {
                            "selection-forward-delete-grid"
                        },
                    )
                }),
            ),
        ] {
            match result {
                Ok(()) => println!("ok   dock={dock} {name}"),
                Err(error) => failures.push(format!("dock={dock} {name}: {error}")),
            }
        }
    }
    match install_mode(&root, true) {
        Ok(()) => {
            for (name, result) in [
                (
                    "focus loss",
                    checked_case("focus loss", || focus_loss_cancels_click(mtm, &ctx)),
                ),
                (
                    "keyboard selection Backspace",
                    checked_case("keyboard selection Backspace", || {
                        keyboard_selection_then_backspace(mtm, &ctx)
                    }),
                ),
                (
                    "reverse drag Backspace",
                    checked_case("reverse drag Backspace", || {
                        reverse_drag_then_backspace(mtm, &ctx)
                    }),
                ),
                (
                    "repeated Backspace",
                    checked_case("repeated Backspace", || {
                        repeated_backspace_continues_after_selection(mtm, &ctx)
                    }),
                ),
                (
                    "modified Backspace",
                    checked_case("modified Backspace", || {
                        modified_backspace_deletes_selection(mtm, &ctx)
                    }),
                ),
                (
                    "word and line selection",
                    checked_case("word and line selection", || {
                        word_and_line_selection_delete(mtm, &ctx)
                    }),
                ),
                (
                    "blank-tail selection",
                    checked_case("blank-tail selection", || {
                        blank_tail_drag_selects_text_and_syncs_the_active_edge(mtm, &ctx)
                    }),
                ),
                (
                    "multi-click caret edge",
                    checked_case("multi-click caret edge", || {
                        multi_click_syncs_the_caret_to_the_right_edge(mtm, &ctx)
                    }),
                ),
                (
                    "stale dock press",
                    checked_case("stale dock press", || {
                        stale_dock_press_cannot_select_a_replacement_report(mtm, &ctx)
                    }),
                ),
                (
                    "split pane locality",
                    checked_case("split pane locality", || {
                        split_pane_keeps_selection_local(mtm, &ctx)
                    }),
                ),
                (
                    "tab locality",
                    checked_case("tab locality", || tab_keeps_selection_local(mtm, &ctx)),
                ),
            ] {
                match result {
                    Ok(()) => println!("ok   dock=true {name}"),
                    Err(error) => failures.push(format!("dock=true {name}: {error}")),
                }
            }
        }
        Err(error) => failures.push(format!("dock=true focus loss setup: {error}")),
    }

    pump(0.2);
    let shells = live_shells();
    if shells != 0 {
        failures.push(format!("{shells} child shell(s) survived fixture teardown"));
    }
    let _ = std::fs::remove_dir_all(&root);
    if failures.is_empty() {
        println!("prompt_click_e2e: 18/18 passed");
    } else {
        for failure in &failures {
            eprintln!("FAIL {failure}");
        }
        panic!("prompt_click_e2e: {}/18 failed", failures.len());
    }
}
