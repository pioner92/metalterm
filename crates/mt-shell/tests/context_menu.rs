//! Ctrl+Return must reach the terminal before AppKit's contextual-menu shortcut.
//! Offscreen AppKit callbacks and the real parser/input encoder; no system keystrokes.

#[cfg(debug_assertions)]
#[allow(dead_code)]
mod common;

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("context_menu requires debug-only probes");
}

#[cfg(debug_assertions)]
fn main() {
    suite::run();
}

#[cfg(debug_assertions)]
mod suite {
    use super::common;

    use std::rc::Rc;

    use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
    use mt_shell::{TerminalView, keys};
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
        NSWindow,
    };
    use objc2_foundation::{MainThreadMarker, NSPoint, NSString};

    fn key(
        window: &NSWindow,
        kind: NSEventType,
        code: u16,
        flags: NSEventModifierFlags,
        repeat: bool,
    ) -> Retained<NSEvent> {
        let text = NSString::from_str("\r");
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind, NSPoint::ZERO, flags, 1.0, window.windowNumber(), None,
            &text, &text, repeat, code,
        ).expect("key event")
    }

    fn mouse(
        window: &NSWindow,
        kind: NSEventType,
        flags: NSEventModifierFlags,
    ) -> Retained<NSEvent> {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, NSPoint::new(20.0, 20.0), flags, 1.0, window.windowNumber(), None,
            0, 1, 0.0,
        ).expect("mouse event")
    }

    fn output(pane: &TerminalView, bytes: &[u8]) {
        assert!(pane.enqueue_session_output_for_restoration_probe(bytes));
        pane.pump_session_once_for_restoration_probe();
    }

    pub fn run() {
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        app.finishLaunching();
        let cx = Rc::new(GpuContext::new(DRAWABLE_FORMAT).expect("Metal context"));
        let f = common::Fixture::compact(mtm, &cx, "context-menu");
        assert!(
            f.pane
                .install_session_output_for_restoration_probe(b"ready")
        );
        f.pane.pump_session_once_for_restoration_probe();

        let mut failures = Vec::new();
        let mut expect = |name: &str, ok: bool| {
            println!("{} {name}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                failures.push(name.to_owned());
            }
        };
        let ctrl = NSEventModifierFlags::Control;
        let event = key(
            &f.window,
            NSEventType::KeyDown,
            keys::vk::RETURN,
            ctrl,
            false,
        );
        expect(
            "keyboard requests cannot create a context menu",
            f.pane.menuForEvent(&event).is_none(),
        );
        for (kind, flags, allowed) in [
            (
                NSEventType::RightMouseDown,
                NSEventModifierFlags::empty(),
                true,
            ),
            (NSEventType::LeftMouseDown, ctrl, true),
            (
                NSEventType::LeftMouseDown,
                NSEventModifierFlags::empty(),
                false,
            ),
            (
                NSEventType::OtherMouseDown,
                NSEventModifierFlags::empty(),
                false,
            ),
        ] {
            let event = mouse(&f.window, kind, flags);
            expect(
                &format!("menu event filter {kind:?}/{flags:?}"),
                f.pane.menuForEvent(&event).is_some() == allowed,
            );
        }

        // Count at the shipped writer boundary: claiming a key without executing it,
        // executing it twice, or erasing Kitty's modifiers all fail these expectations.
        for (protocol, bytes_per_key) in [(b"\x1b[<u".as_slice(), 1), (b"\x1b[>1u".as_slice(), 7)] {
            output(&f.pane, protocol);
            for code in [keys::vk::RETURN, keys::vk::KEYPAD_ENTER] {
                for repeat in [false, true] {
                    let before = Renderer::input_bytes_for_probe();
                    let event = key(&f.window, NSEventType::KeyDown, code, ctrl, repeat);
                    let claimed = f.window.performKeyEquivalent(&event);
                    expect(
                        &format!(
                            "Ctrl+Enter code={code} repeat={repeat} writes exactly {bytes_per_key} bytes"
                        ),
                        claimed && Renderer::input_bytes_for_probe() == before + bytes_per_key,
                    );
                }
            }
            if bytes_per_key == 7 {
                output(&f.pane, b"\x1b[<u");
            }
        }

        for flags in [
            ctrl | NSEventModifierFlags::Shift,
            ctrl | NSEventModifierFlags::Option,
        ] {
            output(&f.pane, b"\x1b[>1u");
            let before = Renderer::input_bytes_for_probe();
            let event = key(
                &f.window,
                NSEventType::KeyDown,
                keys::vk::RETURN,
                flags,
                false,
            );
            expect(
                "additional modifiers retain Kitty encoding",
                f.window.performKeyEquivalent(&event)
                    && Renderer::input_bytes_for_probe() == before + 7,
            );
            output(&f.pane, b"\x1b[<u");
        }

        // Claude requests disambiguation and alternate keys together (CSI > 5 u).
        // Exercise the real parser -> native keyDown -> input encoder seam as well.
        output(&f.pane, b"\x1b[>5u");
        let cyrillic = NSString::from_str("с");
        let russian_ctrl_c = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, ctrl, 1.0, f.window.windowNumber(), None,
            &cyrillic, &cyrillic, false, keys::vk::C,
        ).expect("Russian Ctrl+C event");
        let before = Renderer::input_bytes_for_probe();
        f.pane.keyDown(&russian_ctrl_c);
        expect(
            "Claude's Kitty flags reach the native Russian Ctrl+C encoder",
            Renderer::input_bytes_for_probe() == before + b"\x1b[1089::99;5u".len(),
        );
        output(&f.pane, b"\x1b[<u");

        // Ordinary Return still takes keyDown; neither it nor keyUp is consumed here.
        for (kind, flags) in [
            (NSEventType::KeyDown, NSEventModifierFlags::empty()),
            (NSEventType::KeyUp, ctrl),
        ] {
            let before = Renderer::input_bytes_for_probe();
            let event = key(&f.window, kind, keys::vk::RETURN, flags, false);
            expect(
                "non-shortcut events remain unclaimed",
                !f.pane.performKeyEquivalent(&event) && Renderer::input_bytes_for_probe() == before,
            );
        }

        // The panel's existing keyDown policy dismisses on an unhandled modified chord
        // and passes it to the session. Going through key equivalents must do the same.
        f.pane.toggle_find_for_probe();
        let before = Renderer::input_bytes_for_probe();
        f.pane.keyDown(&event);
        expect(
            "control: Find's normal Ctrl+Return dismisses and passes through once",
            Renderer::input_bytes_for_probe() == before + 1
                && !f.pane.overlay_has_focus_for_probe(),
        );
        f.pane.toggle_find_for_probe();
        let before = Renderer::input_bytes_for_probe();
        expect(
            "Ctrl+Return key equivalent preserves Find's normal keyDown policy",
            f.window.performKeyEquivalent(&event)
                && Renderer::input_bytes_for_probe() == before + 1
                && !f.pane.overlay_has_focus_for_probe(),
        );

        output(&f.pane, b"\x1b[?1049h");
        let right = mouse(
            &f.window,
            NSEventType::RightMouseDown,
            NSEventModifierFlags::empty(),
        );
        expect(
            "alternate-screen TUI still owns the secondary button",
            f.pane.menuForEvent(&right).is_none(),
        );
        let before = Renderer::input_bytes_for_probe();
        expect(
            "Ctrl+Return reaches an alternate-screen TUI",
            f.window.performKeyEquivalent(&event)
                && Renderer::input_bytes_for_probe() == before + 1,
        );
        output(&f.pane, b"\x1b[?1049l\x1b[?1000h");
        expect(
            "mouse reporting still owns the secondary button",
            f.pane.menuForEvent(&right).is_none(),
        );
        output(&f.pane, b"\x1b[?1000l");

        // AppKit traverses split panes in tree order, not responder order.
        let _: () =
            unsafe { objc2::msg_send![&*f.pane, splitRight: None::<&objc2_foundation::NSObject>] };
        let panes = f.panes();
        assert_eq!(panes.len(), 2);
        let other = panes
            .iter()
            .find(|p| !std::ptr::eq(&***p, &*f.pane))
            .expect("second pane");
        assert!(other.install_session_output_for_restoration_probe(b"ready"));
        other.pump_session_once_for_restoration_probe();
        f.window.makeFirstResponder(Some(other));
        let before = Renderer::input_bytes_for_probe();
        expect(
            "unfocused pane declines Ctrl+Return",
            !f.pane.performKeyEquivalent(&event) && Renderer::input_bytes_for_probe() == before,
        );
        expect(
            "window routes Ctrl+Return to the focused split exactly once",
            f.window.performKeyEquivalent(&event)
                && Renderer::input_bytes_for_probe() == before + 1,
        );

        f.pane.shutdown_session_for_restoration_probe();
        other.shutdown_session_for_restoration_probe();
        drop(panes);
        f.close();
        expect(
            "callbacks raised no guarded failures",
            mt_shell::view::guard_failures() == 0,
        );
        assert!(
            failures.is_empty(),
            "{} failures: {failures:?}",
            failures.len()
        );
    }
}
