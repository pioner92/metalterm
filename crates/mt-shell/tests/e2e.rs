//! End-to-end scenarios for the AppKit shell: real windows, real panes, real selectors.
//!
//! Every unit test in mt-shell is a function call. This one drives the app the way a
//! person does — through the selectors the menu items carry and the chords
//! `performKeyEquivalent:` claims — because that is where the failures live that no
//! function call can reach: view-tree surgery, responder-chain routing, window and tab
//! lifetime, and anything that raises an Objective-C exception inside an AppKit callback.
//!
//! **Nothing here synthesises a system keystroke.** A chord is an `NSEvent` built in this
//! process and handed straight to our own `performKeyEquivalent:`. No event is posted to
//! the window server, so no other application can receive one.
//!
//! **How a failure is detected.** `view::guard` swallows both panics and Objective-C
//! exceptions to keep the app alive, so "it did not crash" proves nothing: a broken
//! callback leaves a window that looks perfectly correct. The reading is
//! `guard_failures()`, the monotonic count, with `drain_guard_failures()` for the detail.
//! A panic hook catches what `guard` never sees — the pty reader and writer threads.
//!
//! **The report.** Every scenario, its status and any raised exception with its full name
//! and reason go to `target/e2e-report.md`, whose path is printed at the end.
//!
//! `harness = false`: AppKit is main-thread only, and libtest runs each `#[test]` on a
//! spawned thread, where `MainThreadMarker::new()` is `None`.
//!
//! Run: `cargo test -p mt-shell --test e2e`

mod common;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::Message;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSMenu, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSNotFound, NSPoint, NSRange, NSSize, NSString};

use common::{Fixture, live_shells, pump};
use mt_gpu::{DRAWABLE_FORMAT, GpuContext};
use mt_shell::keys;
use mt_shell::menu;
use mt_shell::view::{GuardFailure, drain_guard_failures, guard_failures};
use mt_shell::{ResizeSnapshot, TerminalView};

// ---------------------------------------------------------------- panic capture

static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Records every panic in the process, then hands off to the hook that was already there
/// so stderr keeps its usual output.
///
/// `guard` only sees panics on the main thread, inside a callback it wraps. This also
/// catches the pty reader and writer threads, where a panic would otherwise kill a session
/// quietly and leave a pane that has simply stopped updating.
fn install_panic_recorder() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_owned();
        if let Ok(mut panics) = PANICS.lock() {
            panics.push(format!("[{thread}] {info}"));
        }
        previous(info);
    }));
}

fn drain_panics() -> Vec<String> {
    match PANICS.lock() {
        Ok(mut panics) => std::mem::take(&mut panics),
        Err(poisoned) => std::mem::take(&mut poisoned.into_inner()),
    }
}

// ---------------------------------------------------------------- the report

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Ok,
    Fail,
    Skip,
}

impl Status {
    fn tag(self) -> &'static str {
        match self {
            Status::Ok => "ok  ",
            Status::Fail => "FAIL",
            Status::Skip => "skip",
        }
    }
}

struct Row {
    scenario: String,
    status: Status,
    detail: String,
    failures: Vec<GuardFailure>,
    panics: Vec<String>,
    /// `(counted, retained)` when the detail buffer filled and dropped the rest.
    capped: Option<(u64, usize)>,
}

#[derive(Default)]
struct Report {
    rows: Vec<Row>,
}

impl Report {
    /// Runs one scenario and attributes everything raised during it to that scenario.
    ///
    /// The body returns its own one-line finding either way: `Err` is a broken expectation
    /// (a pane count that did not change, a menu item nothing responds to), while a raised
    /// exception fails the scenario regardless of what the body concluded — a scenario that
    /// reaches the right end state through a swallowed exception is still broken.
    fn run(&mut self, scenario: &str, body: impl FnOnce() -> Result<String, String>) {
        // Anything still in the buffers belongs to the scenario before this one, which has
        // already reported; taking them here keeps the attribution honest.
        let _ = drain_guard_failures();
        let _ = drain_panics();
        let before = guard_failures();

        let outcome = body();
        // AppKit defers teardown, and a window closing can raise a callback of its own.
        pump(common::TEARDOWN_PUMP);

        let raised = guard_failures() - before;
        let failures = drain_guard_failures();
        let panics = drain_panics();
        let capped = (raised as usize > failures.len()).then_some((raised, failures.len()));
        let status = if raised > 0 || !panics.is_empty() || outcome.is_err() {
            Status::Fail
        } else {
            Status::Ok
        };
        let detail = match outcome {
            Ok(detail) | Err(detail) => detail,
        };
        println!(
            "{} {scenario}: {detail}{}",
            status.tag(),
            match raised {
                0 => String::new(),
                n => format!("  [{n} raised]"),
            }
        );
        self.rows.push(Row {
            scenario: scenario.to_owned(),
            status,
            detail,
            failures,
            panics,
            capped,
        });
    }

    /// A scenario deliberately not run. Recorded, never filtered away: a suite that hides
    /// what it declined to do reports a coverage number that is not true.
    fn skip(&mut self, scenario: &str, why: &str) {
        println!("{} {scenario}: {why}", Status::Skip.tag());
        self.rows.push(Row {
            scenario: scenario.to_owned(),
            status: Status::Skip,
            detail: why.to_owned(),
            failures: Vec::new(),
            panics: Vec::new(),
            capped: None,
        });
    }

    fn count(&self, status: Status) -> usize {
        self.rows.iter().filter(|row| row.status == status).count()
    }

    fn write_and_exit(&self) -> ! {
        let passed = self.count(Status::Ok);
        let failed = self.count(Status::Fail);
        let skipped = self.count(Status::Skip);

        let mut out = String::new();
        let _ = writeln!(out, "# mt-shell e2e report\n");
        let _ = writeln!(
            out,
            "{passed} passed, {failed} failed, {skipped} skipped — {} scenarios\n",
            self.rows.len()
        );
        let _ = writeln!(out, "| scenario | status | detail |");
        let _ = writeln!(out, "| --- | --- | --- |");
        for row in &self.rows {
            let _ = writeln!(
                out,
                "| {} | {} | {} |",
                row.scenario,
                match row.status {
                    Status::Ok => "ok",
                    Status::Fail => "**FAIL**",
                    Status::Skip => "skipped",
                },
                row.detail.replace('|', "\\|")
            );
        }

        if failed > 0 {
            let _ = writeln!(out, "\n## What went wrong\n");
            for row in self.rows.iter().filter(|row| row.status == Status::Fail) {
                let _ = writeln!(out, "### {}\n", row.scenario);
                let _ = writeln!(out, "{}\n", row.detail);
                if let Some((counted, retained)) = row.capped {
                    let _ = writeln!(
                        out,
                        "> {counted} failures counted, {retained} messages retained — the \
                         detail buffer capped, so the list below is not all of them.\n"
                    );
                }
                for failure in &row.failures {
                    let _ = writeln!(
                        out,
                        "- `{}` in `{}` — {}",
                        failure.kind, failure.what, failure.message
                    );
                }
                for panic in &row.panics {
                    let _ = writeln!(out, "- panic — {panic}");
                }
                let _ = writeln!(out);
            }
        }

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/e2e-report.md")
            .canonicalize()
            .unwrap_or_else(|_| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e-report.md")
            });
        if let Err(error) = std::fs::write(&path, &out) {
            eprintln!("could not write {}: {error}", path.display());
        }

        println!("\n{passed} passed, {failed} failed, {skipped} skipped");
        println!("report: {}", path.display());
        std::process::exit(i32::from(failed > 0))
    }
}

// ---------------------------------------------------------------- chords

/// US layout, for exactly the characters the menu tables and the pane chords use.
///
/// `performKeyEquivalent:` reads the key code as well as the characters — the arrows carry
/// no useful character at all — so leaving the code at zero would sweep a chord the app
/// never sees and call it covered. Anything not listed is reported, never guessed at.
/// The virtual key code for a key equivalent's character, **by hand**.
///
/// **Hand-maintained, and a character it does not know is a `FAIL` rather than a skip** —
/// the sweeps below have no other way to build an `NSEvent`, so the failure names this
/// function instead of the chord. That has now happened twice in one session: `R9f-01`
/// added seven menu chords whose characters were all absent, and changing one badge from
/// `⌘=` to `⌘+` broke it again a few commits later (`R9f-09`). **Add the character here in
/// the same change as the chord.** Deriving these from the active layout —
/// `UCKeyTranslate` over `TISCopyCurrentKeyboardLayoutInputSource` — is what would remove
/// the table, and the trap with it.
fn key_code_for(chars: &str) -> Option<u16> {
    Some(match chars {
        "n" => 45,
        "t" => 17,
        "d" => 2,
        "w" => 13,
        "m" => 46,
        "c" => 8,
        "v" => 9,
        "q" => 12,
        "h" => 4,
        "f" => 3,
        "e" => 14,
        "j" => 38,
        "k" => 40,
        "a" => 0,
        "[" => 33,
        "]" => 30,
        "\\" => 42,
        "," => 43,
        "\r" => 36,
        "\t" => 48,
        // `R9f-01`'s set: the View menu's three font sizes, the palette, the two search
        // chords, `⌃⌘=` and the tab digits. Every one of these reached the sweep as
        // `no key code known for …`, which is a *failure* rather than a skip — the table
        // is the sweep's only way to build an event, so a chord it cannot spell is a
        // chord nothing in `appkit` delivers.
        "g" => 5,
        // `+` is Shift-`=`, so it is the same physical key. The View menu badges the
        // chord as `⌘+` because that is what a hand types (`R9f-01`); this is what lets
        // the sweep build an event for it.
        "+" => 24,
        "p" => 35,
        "0" => 29,
        "=" => 24,
        "-" => 27,
        "1" => 18,
        "9" => 25,
        // NSPageUpFunctionKey / NSPageDownFunctionKey / NSHomeFunctionKey / NSEndFunctionKey.
        "\u{f72c}" => 116,
        "\u{f72d}" => 121,
        "\u{f729}" => 115,
        "\u{f72b}" => 119,
        // The private-use codepoints AppKit puts in `characters` for the arrow keys.
        "\u{f700}" => 126,
        "\u{f701}" => 125,
        "\u{f702}" => 123,
        "\u{f703}" => 124,
        _ => return None,
    })
}

struct Chord {
    name: &'static str,
    chars: &'static str,
    shift: bool,
    option: bool,
    control: bool,
    command: bool,
}

/// The chords `TerminalView::performKeyEquivalent:` claims for itself, which the menu
/// tables do not describe. Both input bugs found by hand in this app — the leftmost pane
/// claiming every chord, and `⌘←`/`⌘→` dead in a split's right pane — lived here, and
/// nothing else tests this routing.
///
/// **Hand-maintained together with `key_code_for`.** Add a chord here and its character
/// there in the same change; an unknown character is a test failure, not a skip.
const PANE_CHORDS: &[Chord] = &[
    Chord {
        name: "⌘D split right",
        chars: "d",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⌥← focus left",
        chars: "\u{f702}",
        shift: false,
        option: true,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⌥→ focus right",
        chars: "\u{f703}",
        shift: false,
        option: true,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⌥↑ focus up",
        chars: "\u{f700}",
        shift: false,
        option: true,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⌥↓ focus down",
        chars: "\u{f701}",
        shift: false,
        option: true,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘← line start",
        chars: "\u{f702}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘→ line end",
        chars: "\u{f703}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘↑ scroll back",
        chars: "\u{f700}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘↓ scroll forward",
        chars: "\u{f701}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌃⇥ next tab",
        chars: "\t",
        shift: false,
        option: false,
        control: true,
        command: false,
    },
    Chord {
        name: "⌃⇧⇥ previous tab",
        chars: "\t",
        shift: true,
        option: false,
        control: true,
        command: false,
    },
    Chord {
        name: "⌘⇧] next tab",
        chars: "]",
        shift: true,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⇧[ previous tab",
        chars: "[",
        shift: true,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘F find",
        chars: "f",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⇧↩ maximize pane",
        chars: "\r",
        shift: true,
        option: false,
        control: false,
        command: true,
    },
    // `R9f-01`. These four have no menu row — Ghostty gives them none either — so the
    // menu-derived sweep above cannot reach them and this table is the only thing that
    // delivers them to a real view in a real split.
    Chord {
        name: "⌘1 first tab",
        chars: "1",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘9 last tab",
        chars: "9",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⇞ page history up",
        chars: "\u{f72c}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⇟ page history down",
        chars: "\u{f72d}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    // `⌘⇱`/`⌘⇲` are **older than `R9f-01`** and are here as its control. All four are
    // Command-plus-a-function-key, none is claimed in `performKeyEquivalent:`, and all four
    // therefore report *claimed by nobody — falls through to AppKit*: the sweep stops at the
    // key-equivalent phase, and `keyDown:` is where `scroll_history_key` answers. Without the
    // two controls the new pair's line reads like a chord that does nothing.
    Chord {
        name: "⌘⇱ scroll to top",
        chars: "\u{f729}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
    Chord {
        name: "⌘⇲ scroll to bottom",
        chars: "\u{f72b}",
        shift: false,
        option: false,
        control: false,
        command: true,
    },
];

fn flags(shift: bool, option: bool, control: bool, command: bool) -> NSEventModifierFlags {
    let mut mask = NSEventModifierFlags::empty();
    if shift {
        mask |= NSEventModifierFlags::Shift;
    }
    if option {
        mask |= NSEventModifierFlags::Option;
    }
    if control {
        mask |= NSEventModifierFlags::Control;
    }
    if command {
        mask |= NSEventModifierFlags::Command;
    }
    mask
}

/// Builds the event and offers it where AppKit offers one: the menu bar first, then the
/// window's view tree. In this process only — nothing reaches the window server.
fn send_chord(
    mtm: MainThreadMarker,
    fixture: &Fixture,
    chars: &str,
    mask: NSEventModifierFlags,
) -> Result<String, String> {
    let Some(code) = key_code_for(chars) else {
        return Err(format!(
            "no key code known for {chars:?} — extend key_code_for"
        ));
    };
    send_physical_chord(mtm, fixture, code, chars, mask)
}

/// Like `send_chord`, but keeps the physical ANSI key independent from the characters
/// produced by the active layout. That distinction is the contract under test for a
/// Russian (or other non-Latin) layout and cannot be represented by `key_code_for(chars)`.
fn send_physical_chord(
    mtm: MainThreadMarker,
    fixture: &Fixture,
    key_code: u16,
    chars: &str,
    mask: NSEventModifierFlags,
) -> Result<String, String> {
    let text = NSString::from_str(chars);
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        mask,
        0.0,
        fixture.window.windowNumber(),
        None,
        &text,
        &text,
        false,
        key_code,
    );
    let Some(event) = event else {
        return Err("NSEvent::keyEventWithType… returned nil".to_owned());
    };
    let app = NSApplication::sharedApplication(mtm);
    if let Some(main) = app.mainMenu()
        && main.performKeyEquivalent(&event)
    {
        return Ok("claimed by the menu bar".to_owned());
    }
    if fixture.window.performKeyEquivalent(&event) {
        return Ok("claimed by a view".to_owned());
    }
    Ok("claimed by nobody — falls through to AppKit".to_owned())
}

fn key_event_for_window(
    window: &NSWindow,
    key_code: u16,
    chars: &str,
    mask: NSEventModifierFlags,
) -> Result<Retained<NSEvent>, String> {
    let text = NSString::from_str(chars);
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        mask,
        0.0,
        window.windowNumber(),
        None,
        &text,
        &text,
        false,
        key_code,
    )
    .ok_or_else(|| "NSEvent::keyEventWithType… returned nil".to_owned())
}

fn send_first_responder_key_down(
    window: &NSWindow,
    key_code: u16,
    chars: &str,
    mask: NSEventModifierFlags,
) -> Result<(), String> {
    let event = key_event_for_window(window, key_code, chars, mask)?;
    let responder = window
        .firstResponder()
        .ok_or_else(|| "window has no first responder".to_owned())?;
    unsafe {
        let _: () = objc2::msg_send![&*responder, keyDown: &*event];
    }
    Ok(())
}

fn send_text_key_event(
    mtm: MainThreadMarker,
    fixture: &Fixture,
    event_type: NSEventType,
    repeated: bool,
    key_code: u16,
    text: &NSString,
) -> Result<(), String> {
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        event_type,
        NSPoint::ZERO,
        NSEventModifierFlags::empty(),
        0.0,
        fixture.window.windowNumber(),
        None,
        text,
        text,
        repeated,
        key_code,
    )
    .ok_or_else(|| "NSEvent::keyEventWithType… returned nil for text repeat".to_owned())?;
    NSApplication::sharedApplication(mtm).sendEvent(&event);
    Ok(())
}

/// The native bridge, not only the pure repeat state machine: AppKit receives one press,
/// a run of real `isARepeat` events and the matching release. Depending on the host's
/// press-and-hold policy, either `insertText:` or the guarded fallback owns each repeat;
/// the PTY must observe exactly one character per event in both cases.
fn keyboard_repeat_scenario(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    report.run(
        "held text key crosses AppKit exactly once per repeat",
        || {
            const EVENTS: usize = 33;
            const KEY_CODE_X: u16 = 7;
            let fixture = Fixture::compact(mtm, ctx, "keyboard-repeat");
            let outcome = (|| {
                let text = NSString::from_str("x");
                for index in 0..EVENTS {
                    send_text_key_event(
                        mtm,
                        &fixture,
                        NSEventType::KeyDown,
                        index != 0,
                        KEY_CODE_X,
                        &text,
                    )?;
                }
                send_text_key_event(mtm, &fixture, NSEventType::KeyUp, false, KEY_CODE_X, &text)?;

                let expected = "x".repeat(EVENTS);
                let overrun = "x".repeat(EVENTS + 1);
                let arrived = wait_until(2.0, || {
                    fixture.pane.buffer_occurrences_for_test(&expected) == 1
                });
                // The first 33 echoed bytes could become visible while an erroneous duplicate
                // is still queued behind them. Let the already-submitted local PTY writes
                // settle before asserting that byte 34 never arrived.
                if arrived {
                    pump(0.2);
                }
                let exact = fixture.pane.buffer_occurrences_for_test(&overrun) == 0;
                if arrived && exact {
                    Ok(format!(
                        "{EVENTS} events produced exactly {EVENTS} characters"
                    ))
                } else {
                    Err(format!(
                        "expected run count {}, overrun count {}",
                        fixture.pane.buffer_occurrences_for_test(&expected),
                        fixture.pane.buffer_occurrences_for_test(&overrun),
                    ))
                }
            })();
            fixture.close();
            outcome
        },
    );
}

/// The two user-visible Ghostty parity examples through their real AppKit/PTY effects,
/// not only through the pure key classifier: Russian `⌘K` must erase history and Russian
/// `⌃C` must reach the foreground process as byte 0x03.
fn layout_independent_shortcut_scenarios(
    mtm: MainThreadMarker,
    ctx: &Rc<GpuContext>,
    report: &mut Report,
) {
    report.run("Russian-layout Cmd+K clears screen and scrollback", || {
        let fixture = Fixture::compact(mtm, ctx, "russian-clear-buffer");
        let outcome = (|| {
            fill_shell_buffer(&fixture.pane)?;
            // `fill_shell_buffer` returns once enough history exists, while its producer
            // may still be writing. Queue a marker behind it and wait for completion;
            // otherwise legitimate late output can refill the just-cleared buffer.
            const READY: &str = "MT-RUSSIAN-CLEAR-READY";
            insert_text(&fixture.pane, "printf 'MT-RUSSIAN-%s\\n' CLEAR-READY\r");
            if !wait_until(4.0, || fixture.pane.buffer_occurrences_for_test(READY) == 1) {
                return Err(
                    "the scrollback producer never reached its completion marker".to_owned(),
                );
            }
            let before = fixture.pane.resize_snapshot();
            let claimed = send_physical_chord(
                mtm,
                &fixture,
                keys::vk::K,
                "л",
                NSEventModifierFlags::Command,
            )?;
            pump(0.2);
            let after = fixture.pane.resize_snapshot();
            let old_lines = fixture.pane.buffer_occurrences_for_test("resize-buffer-");
            let marker = fixture.pane.buffer_occurrences_for_test(READY);
            if after.scrollback == 0 && old_lines == 0 && marker == 0 {
                Ok(format!(
                    "{claimed}; scrollback {} → 0 and old screen content disappeared",
                    before.scrollback
                ))
            } else {
                Err(format!(
                    "{claimed}; scrollback {} → {}, old-line occurrences {}, marker occurrences {}",
                    before.scrollback, after.scrollback, old_lines, marker
                ))
            }
        })();
        fixture.close();
        outcome
    });

    report.run("Russian-layout Ctrl+C interrupts the foreground process", || {
        let fixture = Fixture::compact(mtm, ctx, "russian-control-c");
        let outcome = (|| {
            const FAILURE: &str = "MT-RUSSIAN-CTRL-C-FAILED";
            const RECOVERED: &str = "MT-RUSSIAN-CTRL-C-RECOVERED";
            insert_text(
                &fixture.pane,
                "printf 'MT-RUSSIAN-%s\\n' CTRL-C-START; sleep 30; \
                 printf 'MT-RUSSIAN-%s\\n' CTRL-C-FAILED\r",
            );
            if !wait_until(3.0, || {
                fixture
                    .pane
                    .buffer_occurrences_for_test("MT-RUSSIAN-CTRL-C-START")
                    == 1
            }) {
                return Err("the foreground sleep never started".to_owned());
            }
            let text = NSString::from_str("с");
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown,
                NSPoint::ZERO,
                NSEventModifierFlags::Control,
                0.0,
                fixture.window.windowNumber(),
                None,
                &text,
                &text,
                false,
                keys::vk::C,
            )
            .ok_or_else(|| "NSEvent returned nil for Russian Ctrl+C".to_owned())?;
            // A test application with the `Prohibited` activation policy has no NSApp
            // key window. Address the same AppKit callback to the fixture pane directly;
            // the Agent-bridge smoke test separately covers NSApplication.sendEvent.
            unsafe {
                let _: () = objc2::msg_send![&*fixture.pane, keyDown: &*event];
            }
            pump(0.25);
            insert_text(
                &fixture.pane,
                "printf 'MT-RUSSIAN-%s\\n' CTRL-C-RECOVERED\r",
            );
            let recovered = wait_until(4.0, || {
                fixture.pane.buffer_occurrences_for_test(RECOVERED) == 1
            });
            let failed = fixture.pane.buffer_occurrences_for_test(FAILURE);
            if recovered && failed == 0 {
                Ok("foreground sleep stopped and the shell accepted the next command".to_owned())
            } else {
                Err(format!(
                    "recovered marker={recovered}, command-after-sleep marker occurrences={failed}"
                ))
            }
        })();
        fixture.close();
        outcome
    });

    report.run(
        "Russian menu fallback acts only on the focused split pane",
        || {
            let fixture = Fixture::compact(mtm, ctx, "russian-focused-split");
            let outcome = (|| {
                let _: () = unsafe {
                    objc2::msg_send![&*fixture.pane, splitRight: std::ptr::null::<AnyObject>()]
                };
                pump(ACTION_PUMP);
                let panes = fixture.panes();
                let [left, right] = panes.as_slice() else {
                    return Err(format!("split produced {} panes, expected 2", panes.len()));
                };
                if !wait_until(2.0, || right.resize_snapshot().display_ticks > 0) {
                    return Err("the new right pane never started its display link".to_owned());
                }

                // The complete markers must not occur in the echoed command itself. Seeing
                // one is therefore a real post-execution barrier, not merely terminal echo.
                insert_text(left, "printf 'MT-LEFT-%s\\n' SURVIVES\r");
                insert_text(right, "printf 'MT-RIGHT-%s\\n' CLEARS\r");
                if !wait_until(3.0, || {
                    left.buffer_occurrences_for_test("MT-LEFT-SURVIVES") > 0
                        && right.buffer_occurrences_for_test("MT-RIGHT-CLEARS") > 0
                }) {
                    return Err(format!(
                        "the split markers did not arrive: left={}, right={}",
                        left.buffer_occurrences_for_test("MT-LEFT-SURVIVES"),
                        right.buffer_occurrences_for_test("MT-RIGHT-CLEARS")
                    ));
                }
                if !fixture.window.makeFirstResponder(Some(right))
                    || !responder_is(&fixture.window, right)
                {
                    return Err("right pane did not become first responder".to_owned());
                }

                let cleared = send_physical_chord(
                    mtm,
                    &fixture,
                    keys::vk::K,
                    "л",
                    NSEventModifierFlags::Command,
                )?;
                pump(ACTION_PUMP);
                if left.buffer_occurrences_for_test("MT-LEFT-SURVIVES") == 0
                    || right.buffer_occurrences_for_test("MT-RIGHT-CLEARS") != 0
                {
                    return Err(format!(
                        "{cleared}; clear landed on wrong pane: left={}, right={}",
                        left.buffer_occurrences_for_test("MT-LEFT-SURVIVES"),
                        right.buffer_occurrences_for_test("MT-RIGHT-CLEARS")
                    ));
                }

                Ok(format!(
                    "{cleared}; right pane cleared and left pane content survived"
                ))
            })();
            fixture.close();
            outcome
        },
    );

    report.run("background split declines Russian Cmd+W", || {
        menu::install(mtm, &NSApplication::sharedApplication(mtm));
        let fixture = Fixture::compact(mtm, ctx, "russian-focused-close");
        let outcome = (|| {
            let _: () = unsafe {
                objc2::msg_send![&*fixture.pane, splitRight: std::ptr::null::<AnyObject>()]
            };
            pump(ACTION_PUMP);
            let panes = fixture.panes();
            let [left, right] = panes.as_slice() else {
                return Err(format!("split produced {} panes, expected 2", panes.len()));
            };
            if !fixture.window.makeFirstResponder(Some(right))
                || !responder_is(&fixture.window, right)
            {
                return Err("right pane did not become first responder".to_owned());
            }
            let event = key_event_for_window(
                &fixture.window,
                keys::vk::W,
                "ц",
                NSEventModifierFlags::Command,
            )?;
            let background_claimed = left.performKeyEquivalent(&event);
            pump(ACTION_PUMP);
            let panes_after_background = fixture.panes();
            if background_claimed
                || panes_after_background.len() != 2
                || !panes_after_background
                    .iter()
                    .any(|pane| std::ptr::eq(&**pane, &**left))
                || !panes_after_background
                    .iter()
                    .any(|pane| std::ptr::eq(&**pane, &**right))
            {
                return Err(format!(
                    "background={background_claimed}; pane count after background dispatch={}",
                    panes_after_background.len()
                ));
            }

            let focused = send_physical_chord(
                mtm,
                &fixture,
                keys::vk::W,
                "ц",
                NSEventModifierFlags::Command,
            )?;
            let closed = wait_until(2.0, || fixture.panes().len() == 1);
            let panes_after_focused = fixture.panes();
            if closed
                && panes_after_focused
                    .iter()
                    .any(|pane| std::ptr::eq(&**pane, &**left))
                && !panes_after_focused
                    .iter()
                    .any(|pane| std::ptr::eq(&**pane, &**right))
            {
                Ok(format!(
                    "background pane declined; {focused}; only the focused right pane closed"
                ))
            } else {
                Err(format!(
                    "{focused}; focused close left {} panes, left-present={}, right-present={}",
                    panes_after_focused.len(),
                    panes_after_focused
                        .iter()
                        .any(|pane| std::ptr::eq(&**pane, &**left)),
                    panes_after_focused
                        .iter()
                        .any(|pane| std::ptr::eq(&**pane, &**right))
                ))
            }
        })();
        fixture.close();
        outcome
    });
}

// ---------------------------------------------------------------- scenarios

/// Menu items this suite will not send, and why. Each one is reported as a skip rather
/// than filtered out silently.
fn menu_skip_reason(selector: &str) -> Option<&'static str> {
    Some(match selector {
        "terminate:" => "would end the test process",
        "hide:" => "would hide the app the developer is working in",
        "hideOtherApplications:" => "would hide the developer's other windows",
        "closeAllWindows:" => "tears down every fixture at once; covered by its own scenario",
        "orderFrontStandardAboutPanel:" => "puts a real panel on the developer's screen",
        "reportIssue:" | "viewReleaseNotes:" => {
            "opens the developer's default browser; covered by the menu table tests instead"
        }
        "copy:" | "paste:" => {
            "reads and writes the developer's real NSPasteboard, which cannot be restored \
             losslessly — cover the selection model instead"
        }
        "performMiniaturize:" => "miniaturises to the Dock, which is visible and animated",
        "showAllTabs:" => {
            "enters modal menu tracking; selector and stable-ID item actions are covered by tab_title"
        }
        _ => return None,
    })
}

/// One entry of the real menu bar: the path a user would read, and the action and target
/// AppKit would actually use.
struct MenuEntry {
    path: String,
    action: Sel,
    /// `Some` for the items `MTMenuTarget` owns explicitly, `None` for the ones
    /// deliberately left to the responder chain.
    target: Option<Retained<AnyObject>>,
    /// The key equivalent as the built item carries it — empty for an item with no chord.
    key: String,
    mask: NSEventModifierFlags,
}

/// Walks the menu the app really builds, rather than the tables it builds it from.
///
/// This catches a table entry that never made it into the menu, and it gets each item's
/// routing right without a second copy of it: app-level selectors such as `openSettings:`,
/// `newWindow:` and `reportIssue:` are targeted at `MTMenuTarget` on purpose, because the
/// responder chain is exactly what goes missing when no terminal window is key. The rest
/// carry no target and go down the chain. A sweep that sent everything the same way would
/// report the targeted entries as broken, which they are not.
fn menu_entries(menu: &NSMenu, prefix: &str, out: &mut Vec<MenuEntry>) {
    for item in menu.itemArray().iter() {
        let title = item.title().to_string();
        let path = if prefix.is_empty() {
            title.clone()
        } else {
            format!("{prefix} › {title}")
        };
        if let Some(submenu) = item.submenu() {
            menu_entries(&submenu, &path, out);
        } else if let Some(action) = item.action() {
            out.push(MenuEntry {
                path,
                action,
                target: item.target(),
                key: item.keyEquivalent().to_string(),
                mask: item.keyEquivalentModifierMask(),
            });
        }
    }
}

/// Every item in the built menu bar, each on its own fresh window.
///
/// The fixture is rebuilt per item deliberately: half of these close something, and a
/// scenario that inherited a torn-down window from the one before it would report a
/// failure that belongs to its neighbour.
fn menu_sweep(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    let app = NSApplication::sharedApplication(mtm);
    menu::install(mtm, &app);
    let mut entries = Vec::new();
    match app.mainMenu() {
        Some(main) => menu_entries(&main, "", &mut entries),
        None => {
            report.run("menu bar is installed", || {
                Err("menu::install left NSApp with no main menu".to_owned())
            });
            return;
        }
    }

    for entry in entries {
        // Selectors are ASCII by construction; the fallback exists so a surprise cannot
        // silently drop an item out of the sweep.
        let selector = entry
            .action
            .name()
            .to_str()
            .unwrap_or("<non-utf8 selector>");
        let scenario = format!("menu {}", entry.path);
        if let Some(why) = menu_skip_reason(selector) {
            report.skip(&scenario, why);
            continue;
        }
        report.run(&scenario, || {
            let fixture = Fixture::compact(mtm, ctx, "menu-sweep");
            let handled = match &entry.target {
                // Explicitly targeted: exactly what AppKit does for these application actions.
                Some(target) => unsafe {
                    app.sendAction_to_from(entry.action, Some(target), Some(&*fixture.pane))
                },
                // No target, so the responder chain decides — and it is asked of the pane,
                // which is where AppKit starts: at the first responder, walking up through
                // the superviews to the window. Two wrong ways to ask this, both of which
                // produced a report full of phantom failures before being caught:
                // `sendAction:to:from:` with a nil target begins at `[NSApp keyWindow]`,
                // which an app under `Prohibited` activation policy never has; and
                // `tryToPerform:` sent to the *window* begins at the window and never
                // descends into its views, so `splitRight:` looked unreachable while
                // `performClose:` looked fine only because `NSWindow` implements it itself.
                None => unsafe {
                    fixture
                        .pane
                        .tryToPerform_with(entry.action, Some(&*fixture.pane))
                },
            };
            pump(ACTION_PUMP);
            for window in app.windows().iter() {
                if window.isVisible() {
                    window.close();
                }
            }
            fixture.close();
            if handled {
                Ok(format!("{selector} reached its target"))
            } else {
                Err(format!(
                    "nothing answers {selector} from a pane, so the item is always disabled"
                ))
            }
        });
    }
}

/// Every chord: the key equivalents the built menu carries, then the ones the pane claims
/// for itself.
///
/// Taken off the built menu rather than the tables, so a chord that never reached an
/// `NSMenuItem` — or reached one with the wrong modifier mask — shows up here. Whether a
/// chord is *claimed* is not asserted: an unclaimed key equivalent correctly falls through
/// to AppKit for several of these, and a headless run under `Prohibited` activation policy
/// has no key window for the responder chain to start from. What is asserted is that
/// delivering it raises nothing — which is what the crash class this suite exists for
/// looks like.
fn chord_sweep(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    let app = NSApplication::sharedApplication(mtm);
    menu::install(mtm, &app);
    let mut entries = Vec::new();
    if let Some(main) = app.mainMenu() {
        menu_entries(&main, "", &mut entries);
    }

    for entry in entries.iter().filter(|entry| !entry.key.is_empty()) {
        let selector = entry
            .action
            .name()
            .to_str()
            .unwrap_or("<non-utf8 selector>");
        let scenario = format!("chord {} ({:?})", entry.path, entry.key);
        if let Some(why) = menu_skip_reason(selector) {
            report.skip(&scenario, why);
            continue;
        }
        report.run(&scenario, || {
            let fixture = Fixture::compact(mtm, ctx, "chord-sweep");
            let sent = send_chord(mtm, &fixture, &entry.key, entry.mask);
            pump(ACTION_PUMP);
            for window in app.windows().iter() {
                if window.isVisible() {
                    window.close();
                }
            }
            fixture.close();
            sent
        });
    }

    for chord in PANE_CHORDS {
        let mask = flags(chord.shift, chord.option, chord.control, chord.command);
        report.run(&format!("chord pane › {}", chord.name), || {
            let fixture = Fixture::compact(mtm, ctx, "chord-sweep");
            // Two panes, because half of these mean nothing in a single-pane window, and
            // the split's right-hand pane is where the last routing bug lived.
            let _: () = unsafe {
                objc2::msg_send![&*fixture.pane, splitRight: std::ptr::null::<AnyObject>()]
            };
            pump(ACTION_PUMP);
            let panes = fixture.panes();
            let target = panes
                .last()
                .cloned()
                .unwrap_or_else(|| fixture.pane.clone());
            fixture.window.makeFirstResponder(Some(&*target));
            let sent = send_chord(mtm, &fixture, chord.chars, mask);
            pump(ACTION_PUMP);
            fixture.close();
            sent.map(|claimed| format!("delivered to the right-hand pane, {claimed}"))
        });
    }
}

fn responder_is(window: &NSWindow, pane: &TerminalView) -> bool {
    window
        .firstResponder()
        .and_then(|responder| responder.downcast::<TerminalView>().ok())
        .is_some_and(|responder| std::ptr::eq(&*responder, pane))
}

fn pane_created_after(
    panes: Vec<Retained<TerminalView>>,
    known: &[&TerminalView],
) -> Option<Retained<TerminalView>> {
    panes
        .into_iter()
        .find(|pane| !known.iter().any(|known| std::ptr::eq(&**pane, *known)))
}

/// Splits nested three deep and unwound again, which is the surgery `⌘D`, `⇧⌘D`, and
/// `⌘W` perform on the view tree in all four directions.
fn split_scenarios(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    for (name, selector) in [
        ("right", "splitRight:"),
        ("left", "splitLeft:"),
        ("down", "splitDown:"),
        ("up", "splitUp:"),
    ] {
        report.run(
            &format!("split {name} × 3, then close back to one"),
            || {
                let fixture = Fixture::new(mtm, ctx, "splits");
                let selector = menu::selector_of(selector).expect("selector");
                let close = menu::selector_of("performClose:").expect("selector");
                // Sent to the pane itself rather than through `NSApp`: a menu invocation
                // reaches whichever pane holds the keyboard, and naming that pane directly is
                // how this scenario controls *which* one gets split.
                let mut counts = vec![fixture.panes().len()];
                for _ in 0..3 {
                    let panes = fixture.panes();
                    let target = panes
                        .last()
                        .cloned()
                        .unwrap_or_else(|| fixture.pane.clone());
                    let _: bool = unsafe { target.tryToPerform_with(selector, Some(&*target)) };
                    pump(0.3);
                    counts.push(fixture.panes().len());
                }
                if counts != vec![1, 2, 3, 4] {
                    let detail = format!("pane counts {counts:?}, want [1, 2, 3, 4]");
                    fixture.close();
                    return Err(detail);
                }
                let mut unwind = Vec::new();
                for _ in 0..3 {
                    let panes = fixture.panes();
                    let Some(target) = panes.last().cloned() else {
                        break;
                    };
                    let _: bool = unsafe { target.tryToPerform_with(close, Some(&*target)) };
                    pump(0.3);
                    unwind.push(fixture.panes().len());
                }
                let ok = unwind == vec![3, 2, 1];
                let detail = format!("opened {counts:?}, closed back {unwind:?}");
                fixture.close();
                if ok { Ok(detail) } else { Err(detail) }
            },
        );
    }

    report.run(
        "mixed 2×2 split navigation follows geometry and creation order",
        || {
            let fixture = Fixture::new(mtm, ctx, "split-navigation");
            let outcome = (|| {
                let a = fixture.pane.clone();
                let split_right = menu::selector_of("splitRight:").expect("selector");
                let split_down = menu::selector_of("splitDown:").expect("selector");

                let _: bool = unsafe { a.tryToPerform_with(split_right, Some(&*a)) };
                pump(0.25);
                let b = pane_created_after(fixture.panes(), &[&a])
                    .ok_or_else(|| "split right did not create B".to_owned())?;

                let _: bool = unsafe { a.tryToPerform_with(split_down, Some(&*a)) };
                pump(0.25);
                let c = pane_created_after(fixture.panes(), &[&a, &b])
                    .ok_or_else(|| "split down did not create C".to_owned())?;

                let _: bool = unsafe { b.tryToPerform_with(split_down, Some(&*b)) };
                pump(0.25);
                let d = pane_created_after(fixture.panes(), &[&a, &b, &c])
                    .ok_or_else(|| "second split down did not create D".to_owned())?;

                for (from, selector, want, label) in [
                    (&*b, "selectSplitLeft:", &*a, "B ← A"),
                    (&*c, "selectSplitRight:", &*d, "C → D"),
                    (&*a, "selectSplitBelow:", &*c, "A ↓ C"),
                    (&*d, "selectSplitAbove:", &*b, "D ↑ B"),
                ] {
                    fixture.window.makeFirstResponder(Some(from));
                    let action = menu::selector_of(selector).expect("selector");
                    let _: bool = unsafe { from.tryToPerform_with(action, Some(from)) };
                    pump(0.05);
                    if !responder_is(&fixture.window, want) {
                        return Err(format!("directional focus failed at {label}"));
                    }
                }

                // Tree order is A,C,B,D for this construction; creation order is A,B,C,D.
                // Ghostty specifies previous/next in the latter order.
                let next = menu::selector_of("selectNextSplit:").expect("selector");
                for (from, want, label) in [
                    (&*a, &*b, "A → B"),
                    (&*b, &*c, "B → C"),
                    (&*c, &*d, "C → D"),
                    (&*d, &*a, "D → A wrap"),
                ] {
                    fixture.window.makeFirstResponder(Some(from));
                    let _: bool = unsafe { from.tryToPerform_with(next, Some(from)) };
                    pump(0.05);
                    if !responder_is(&fixture.window, want) {
                        return Err(format!("creation-order focus failed at {label}"));
                    }
                }
                let previous = menu::selector_of("selectPreviousSplit:").expect("selector");
                fixture.window.makeFirstResponder(Some(&*a));
                let _: bool = unsafe { a.tryToPerform_with(previous, Some(&*a)) };
                pump(0.05);
                if !responder_is(&fixture.window, &d) {
                    return Err("previous did not wrap A → D".to_owned());
                }

                Ok("directions B←A, C→D, A↓C, D↑B; cycle A→B→C→D→A".to_owned())
            })();
            fixture.close();
            outcome
        },
    );
}

/// The action and target the built menu carries for one selector, so a scenario invokes it
/// the way the menu does instead of guessing at its routing.
fn menu_action(app: &NSApplication, selector: &str) -> Option<MenuEntry> {
    let mut entries = Vec::new();
    let main = app.mainMenu()?;
    menu_entries(&main, "", &mut entries);
    entries
        .into_iter()
        .find(|entry| entry.action.name().to_str() == Ok(selector))
}

/// Windows still on screen. `app.windows()` also holds every closed one, because the
/// fixture sets `releasedWhenClosed: false` to keep its handle valid — counting those made
/// an early version of this suite report "38 windows → 38" and call it a failure.
fn visible_windows(app: &NSApplication) -> usize {
    app.windows().iter().filter(|w| w.isVisible()).count()
}

// ---------------------------------------------------------------- resize probes

/// How long the menu and chord sweeps let the run loop turn after delivering an action.
///
/// What the sweeps assert is that delivering the action raises nothing and reaches a
/// target; the effect itself — a split made, a window opened — is not read back, so there
/// is no condition to wait on and the pump only has to outlast the deferred work the
/// action queues. 150 ms is nine display-link ticks at 60 Hz. It was 300 ms, and at
/// eighty-four sweep scenarios the difference is 13 s of a run; the guard-failure counts
/// were identical at both over repeated runs.
const ACTION_PUMP: f64 = 0.15;

/// Run AppKit while waiting for a model/layer condition. Sleeping the main thread would
/// stop the display link, the PTY pump and the layout callbacks that make it become true.
fn wait_until(timeout: f64, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        pump(0.04);
    }
    ready()
}

fn close_enough(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1.0
}

fn describe_resize(snapshot: ResizeSnapshot) -> String {
    format!(
        "{:.0}×{:.0} pt @ {:.0}x → layer {:.0}×{:.0} px, grid {:?}, PTY {:?}, \
         alt {}, history {}, view {}, anchor {:.0}px, cursor {:?}, frames {}/{}",
        snapshot.bounds_points[0],
        snapshot.bounds_points[1],
        snapshot.backing_scale,
        snapshot.drawable_pixels[0],
        snapshot.drawable_pixels[1],
        snapshot.grid,
        snapshot.session_grid,
        snapshot.alternate,
        snapshot.scrollback,
        snapshot.view_offset,
        snapshot.anchor_blank_pixels,
        snapshot.cursor,
        snapshot.submitted_frames,
        snapshot.display_ticks,
    )
}

/// Verifies every resize boundary, not just the final pane count.
fn checked_resize(pane: &TerminalView) -> Result<ResizeSnapshot, String> {
    let snapshot = pane.resize_snapshot();
    let expected = [
        snapshot.bounds_points[0] * snapshot.backing_scale,
        snapshot.bounds_points[1] * snapshot.backing_scale,
    ];
    let detail = describe_resize(snapshot);
    if !close_enough(snapshot.drawable_pixels[0], expected[0])
        || !close_enough(snapshot.drawable_pixels[1], expected[1])
    {
        return Err(format!("view/layer disagree: {detail}"));
    }
    if !close_enough(snapshot.viewport_pixels[0], snapshot.drawable_pixels[0])
        || !close_enough(snapshot.viewport_pixels[1], snapshot.drawable_pixels[1])
    {
        return Err(format!("layer/renderer disagree: {detail}"));
    }
    if snapshot.grid.0 == 0 || snapshot.grid.1 == 0 {
        return Err(format!("resize produced an empty grid: {detail}"));
    }
    if snapshot.session_grid != Some(snapshot.grid) {
        return Err(format!("renderer/PTY disagree: {detail}"));
    }
    if snapshot.view_offset > snapshot.scrollback {
        return Err(format!("viewport escaped its history: {detail}"));
    }
    if let Some((col, row)) = snapshot.cursor
        && (col >= snapshot.grid.0 || row >= snapshot.grid.1)
    {
        return Err(format!("cursor escaped the resized grid: {detail}"));
    }
    Ok(snapshot)
}

/// Waits through AppKit's deferred layout and the PTY pump, retaining the last mismatch
/// as the failure rather than turning a slow callback into an unhelpful timeout.
fn settled_resize(pane: &TerminalView) -> Result<ResizeSnapshot, String> {
    let mut last = checked_resize(pane);
    let ok = wait_until(2.0, || {
        last = checked_resize(pane);
        last.is_ok()
    });
    if ok {
        last
    } else {
        Err(last
            .err()
            .unwrap_or_else(|| "resize never settled".to_owned()))
    }
}

fn resize_window(fixture: &Fixture, size: NSSize) -> Result<Vec<ResizeSnapshot>, String> {
    fixture.window.setContentSize(size);
    pump(0.08);
    fixture
        .panes()
        .iter()
        .map(|pane| settled_resize(pane))
        .collect()
}

/// Runs the same begin/change/end transaction AppKit sends for an interactive window drag.
/// `viewDidEndLiveResize` is paired even when an intermediate geometry assertion fails.
fn live_resize_window(fixture: &Fixture, sizes: &[NSSize]) -> Result<Vec<ResizeSnapshot>, String> {
    let pane: &objc2_app_kit::NSView = &fixture.pane;
    unsafe {
        let _: () = objc2::msg_send![pane, viewWillStartLiveResize];
    }
    let outcome = sizes
        .iter()
        .try_fold(Vec::with_capacity(sizes.len()), |mut states, size| {
            states.push(resize_window(fixture, *size)?[0]);
            Ok(states)
        });
    unsafe {
        let _: () = objc2::msg_send![pane, viewDidEndLiveResize];
    }
    outcome
}

/// Sends committed text directly to this process's NSTextInputClient. Nothing is posted
/// to the window server, and no other application can receive it.
fn insert_text(pane: &TerminalView, text: &str) {
    let string = NSString::from_str(text);
    let replacement = NSRange::new(NSNotFound as usize, 0);
    unsafe {
        let _: () = objc2::msg_send![pane, insertText: &*string, replacementRange: replacement];
    }
}

/// Fill both the visible grid and a substantial scrollback with long logical lines. The
/// horizontal cases therefore exercise real reflow rather than resizing an empty prompt.
fn fill_shell_buffer(pane: &TerminalView) -> Result<ResizeSnapshot, String> {
    insert_text(
        pane,
        "command /bin/sh -c 'i=0; while [ $i -lt 220 ]; do printf \
         \"resize-buffer-%03d-abcdefghijklmnopqrstuvwxyz-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ\\n\" \
         \"$i\"; i=$((i+1)); done'\r",
    );
    let mut snapshot = pane.resize_snapshot();
    let filled = wait_until(5.0, || {
        snapshot = pane.resize_snapshot();
        snapshot.scrollback > usize::from(snapshot.grid.1) * 2
            && snapshot.session_grid == Some(snapshot.grid)
    });
    if !filled {
        return Err(format!(
            "the shell never filled the buffer: {}",
            describe_resize(snapshot)
        ));
    }
    settled_resize(pane)
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn tui_records(path: &Path) -> Vec<(u32, u16, u16)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let redraw = fields.next()?.parse().ok()?;
            let rows = fields.next()?.parse().ok()?;
            let cols = fields.next()?.parse().ok()?;
            Some((redraw, rows, cols))
        })
        .collect()
}

fn tui_saw_grid(path: &Path, grid: (u16, u16)) -> bool {
    tui_records(path)
        .iter()
        .any(|(_, rows, cols)| (*cols, *rows) == grid)
}

fn start_resize_tui(pane: &TerminalView) -> Result<PathBuf, String> {
    let report = std::env::temp_dir().join(format!(
        "metal-terminal-resize-tui-{}.log",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&report);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resize-tui.sh");
    insert_text(
        pane,
        &format!(
            "command /bin/sh {} {}\r",
            shell_quote(&script),
            shell_quote(&report)
        ),
    );

    let entered = wait_until(5.0, || {
        let snapshot = pane.resize_snapshot();
        snapshot.alternate
            && snapshot.session_grid == Some(snapshot.grid)
            && tui_saw_grid(&report, snapshot.grid)
    });
    if !entered {
        let snapshot = pane.resize_snapshot();
        let records = tui_records(&report);
        let _ = std::fs::remove_file(&report);
        return Err(format!(
            "resize TUI did not enter and redraw: {}; records {records:?}",
            describe_resize(snapshot)
        ));
    }
    Ok(report)
}

fn stop_resize_tui(pane: &TerminalView, report: &Path) -> Result<ResizeSnapshot, String> {
    insert_text(pane, "quit\r");
    let left = wait_until(5.0, || !pane.resize_snapshot().alternate);
    let snapshot = settled_resize(pane)?;
    let _ = std::fs::remove_file(report);
    if left {
        Ok(snapshot)
    } else {
        Err(format!(
            "resize TUI did not leave the alternate screen: {}",
            describe_resize(snapshot)
        ))
    }
}

/// The FTXUI `task_manager` program from the resize regression report. It is not
/// redistributed with the repository: place an arm64 build at the default path below, or
/// point `MT_E2E_TASK_MANAGER` at one, and the scenario runs; otherwise it is a recorded skip.
#[cfg(target_arch = "aarch64")]
fn task_manager_binary() -> Option<PathBuf> {
    let path = std::env::var_os("MT_E2E_TASK_MANAGER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/bin/task_manager-aarch64-apple-darwin")
        });
    path.is_file().then_some(path)
}

#[cfg(target_arch = "aarch64")]
fn start_task_manager(pane: &TerminalView, binary: &Path) -> Result<PathBuf, String> {
    let scratch = std::env::temp_dir().join(format!(
        "metal-terminal-task-manager-e2e-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch)
        .map_err(|error| format!("could not create task_manager scratch directory: {error}"))?;
    insert_text(
        pane,
        &format!(
            "cd {} && stty size > pre-exec-size && command {}\r",
            shell_quote(&scratch),
            shell_quote(binary)
        ),
    );

    let entered = wait_until(5.0, || {
        let snapshot = pane.resize_snapshot();
        snapshot.alternate && pane.buffer_occurrences_for_test("[a] Add") == 1
    });
    if entered {
        Ok(scratch)
    } else {
        let detail = format!(
            "task_manager did not enter its alternate-screen UI: {}",
            describe_resize(pane.resize_snapshot())
        );
        let _ = std::fs::remove_dir_all(&scratch);
        Err(detail)
    }
}

#[cfg(target_arch = "aarch64")]
fn stop_task_manager(pane: &TerminalView, scratch: &Path) -> Result<(), String> {
    insert_text(pane, "q");
    let left = wait_until(5.0, || !pane.resize_snapshot().alternate);
    let _ = std::fs::remove_dir_all(scratch);
    if left {
        Ok(())
    } else {
        Err(format!(
            "task_manager did not leave the alternate screen: {}",
            describe_resize(pane.resize_snapshot())
        ))
    }
}

fn executable_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

fn nvim_marker(grid: (u16, u16)) -> String {
    format!("NVIM-E2E {}x{}", grid.0, grid.1)
}

fn last_row_contains(pane: &TerminalView, grid: (u16, u16), marker: &str) -> bool {
    pane.select_line_for_test(grid.1.saturating_sub(1))
        .is_some_and(|line| line.contains(marker))
}

fn start_nvim(pane: &TerminalView) -> Result<PathBuf, String> {
    let binary = executable_on_path("nvim").ok_or_else(|| {
        "Neovim is required for the live resize E2E but was not on PATH".to_owned()
    })?;
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nvim-e2e.vim");
    let scratch =
        std::env::temp_dir().join(format!("metal-terminal-nvim-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch)
        .map_err(|error| format!("could not create Neovim scratch directory: {error}"))?;
    insert_text(
        pane,
        &format!(
            "cd {} && stty size > pre-exec-size && command {} -u {} -i NONE -n --noplugin\r",
            shell_quote(&scratch),
            shell_quote(binary),
            shell_quote(&config)
        ),
    );

    let entered = wait_until(5.0, || {
        let snapshot = pane.resize_snapshot();
        snapshot.alternate
            && snapshot.session_grid == Some(snapshot.grid)
            && last_row_contains(pane, snapshot.grid, &nvim_marker(snapshot.grid))
    });
    if entered {
        Ok(scratch)
    } else {
        let snapshot = pane.resize_snapshot();
        let detail = format!(
            "Neovim did not render its {:?} status line on the last row: {}",
            nvim_marker(snapshot.grid),
            describe_resize(snapshot)
        );
        let _ = std::fs::remove_dir_all(&scratch);
        Err(detail)
    }
}

fn stop_nvim(pane: &TerminalView, scratch: &Path) -> Result<(), String> {
    insert_text(pane, ":qa!\r");
    let left = wait_until(5.0, || !pane.resize_snapshot().alternate);
    let _ = std::fs::remove_dir_all(scratch);
    if left {
        Ok(())
    } else {
        Err(format!(
            "Neovim did not leave the alternate screen: {}",
            describe_resize(pane.resize_snapshot())
        ))
    }
}

const CODEX_RESIZE_MARKER: &str = "CODEX-RESIZE-MONSTER";
const CODEX_RESIZE_EXITED: &str = "CODEX-RESIZE-FIXTURE-EXITED";

fn start_codex_resize_fixture(pane: &TerminalView) -> Result<PathBuf, String> {
    let report = std::env::temp_dir().join(format!(
        "metal-terminal-resize-codex-{}.log",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&report);
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resize-codex-primary.sh");
    insert_text(
        pane,
        &format!(
            "command /bin/sh {} {}\r",
            shell_quote(&script),
            shell_quote(&report)
        ),
    );

    let entered = wait_until(5.0, || {
        let snapshot = pane.resize_snapshot();
        !snapshot.alternate
            && snapshot.session_grid == Some(snapshot.grid)
            && tui_saw_grid(&report, snapshot.grid)
            && pane.buffer_occurrences_for_test(CODEX_RESIZE_MARKER) == 1
    });
    if entered {
        Ok(report)
    } else {
        let detail = format!(
            "Codex-like primary fixture did not draw once: {}; records {:?}; copies {}",
            describe_resize(pane.resize_snapshot()),
            tui_records(&report),
            pane.buffer_occurrences_for_test(CODEX_RESIZE_MARKER)
        );
        let _ = std::fs::remove_file(&report);
        Err(detail)
    }
}

fn stop_codex_resize_fixture(pane: &TerminalView, report: &Path) -> Result<(), String> {
    insert_text(pane, "quit\r");
    let stopped = wait_until(5.0, || {
        pane.buffer_occurrences_for_test(CODEX_RESIZE_EXITED) == 1
    });
    let _ = std::fs::remove_file(report);
    if stopped {
        Ok(())
    } else {
        Err("Codex-like primary fixture did not exit".into())
    }
}

/// New Tab, then close the window. Custom tabs share one AppKit window while retaining one
/// shell each, so this catches both accidental native regrouping and incomplete teardown.
fn tab_scenarios(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    report.run("new tab × 2, then close the group", || {
        let app = NSApplication::sharedApplication(mtm);
        let Some(new_tab) = menu_action(&app, "newTab:") else {
            return Err("the built menu has no newTab: item".to_owned());
        };
        let baseline = live_shells();
        let fixture = Fixture::new(mtm, ctx, "tabs");
        let alone = live_shells();
        let mut product_fallback_seen = false;
        for _ in 0..2 {
            let _: bool = unsafe {
                app.sendAction_to_from(
                    new_tab.action,
                    new_tab.target.as_deref(),
                    Some(&*fixture.pane),
                )
            };
            // Sample the complete pending-session interval, not just its settled end. A
            // one-pump `Metalterm` fallback is visible to a person but would disappear
            // before the final header assertion below.
            let deadline = Instant::now() + Duration::from_secs_f64(0.4);
            while Instant::now() < deadline {
                let header = mt_shell::window_background::tab_header_snapshot(&fixture.window);
                product_fallback_seen |= header
                    .selected
                    .and_then(|index| header.labels.get(index))
                    .is_some_and(|label| label == "Metalterm");
                pump(0.01);
            }
        }
        let opened = live_shells();
        let header = mt_shell::window_background::tab_header_snapshot(&fixture.window);
        let custom_geometry = mt_shell::window_background::tab_count(&fixture.window) == 3
            && fixture.window.tabGroup().is_none()
            && header.installed
            && !header.native_bar_visible
            && header.labels.len() == 3
            && header.selected == Some(2);
        let selected = mt_shell::window_background::select_tab(&fixture.window, 0);
        fixture.window.makeKeyAndOrderFront(None);
        fixture.window.makeFirstResponder(Some(&fixture.pane));
        pump(0.25);
        insert_text(&fixture.pane, "printf '\\033[?1049h'\r");
        let header_points = header.band_height_milli as f64 / 1_000.0;
        let mut snapshot = fixture.pane.resize_snapshot();
        let protected = wait_until(3.0, || {
            snapshot = fixture.pane.resize_snapshot();
            snapshot.alternate
                && (snapshot.chrome_top_pixels - header_points * snapshot.backing_scale).abs()
                    <= 1.0
                && (snapshot.feed_clip_pixels[0] - snapshot.chrome_top_pixels).abs() <= 1.0
                && !snapshot.header_controls_visible
        });
        let geometry = if custom_geometry && selected && protected {
            Ok(format!(
                "three custom tabs share window {}; alternate content starts at local {:.0}px \
                 below the material-backed custom header",
                fixture.window.windowNumber(),
                snapshot.feed_clip_pixels[0]
            ))
        } else {
            Err(format!(
                "custom_geometry={custom_geometry}, selected={selected}, alt={}, local clip \
                 {:.0}px, pane chrome {:.0}px, header={header:?}, native_group={}",
                snapshot.alternate,
                snapshot.feed_clip_pixels[0],
                snapshot.chrome_top_pixels,
                fixture.window.tabGroup().is_some()
            ))
        };
        insert_text(&fixture.pane, "printf '\\033[?1049l'\r");
        let left_alt = wait_until(2.0, || !fixture.pane.resize_snapshot().alternate);
        let geometry = if left_alt {
            geometry
        } else {
            Err("tab geometry fixture did not leave the alternate screen".to_owned())
        };
        fixture.window.close();
        fixture.close();
        pump(0.6);
        let left = live_shells();
        let detail = format!(
            "shells {baseline} → {alone} with the fixture → {opened} with two tabs → {left} \
             after closing"
        );
        // Each custom tab still owns one shell, so two tabs must be two more shells —
        // "more than before" would pass with one. Window teardown backgrounds a 200 ms
        // grace, so the return is "came back down".
        if opened == alone + 2 && left <= baseline && !product_fallback_seen {
            geometry.map(|geometry| format!("{detail}; {geometry}"))
        } else {
            Err(format!(
                "{detail}; product_fallback_seen={product_fallback_seen}"
            ))
        }
    });
}

/// New Window, twice, then closed. Separate from tabs because the grouping rules differ.
fn window_scenarios(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    report.run(
        "Russian-layout Cmd+comma opens Settings and Cmd+W closes it",
        || {
            let app = NSApplication::sharedApplication(mtm);
            let fixture = Fixture::new(mtm, ctx, "russian-settings-window");
            let existing: Vec<_> = app
                .windows()
                .iter()
                .map(|window| window.windowNumber())
                .collect();
            let opened = send_physical_chord(
                mtm,
                &fixture,
                keys::vk::COMMA,
                "б",
                NSEventModifierFlags::Command,
            )?;
            pump(0.2);
            let settings = app
                .windows()
                .iter()
                .find(|window| {
                    window.isVisible()
                        && !existing.contains(&window.windowNumber())
                        && common::panes(window).is_empty()
                })
                .map(|window| window.retain());
            let Some(settings) = settings else {
                fixture.close();
                return Err(format!("{opened}; no settings window appeared"));
            };

            let text = NSString::from_str("ц");
            let close = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown,
                NSPoint::ZERO,
                NSEventModifierFlags::Command,
                0.0,
                settings.windowNumber(),
                None,
                &text,
                &text,
                false,
                keys::vk::W,
            )
            .ok_or_else(|| "NSEvent returned nil for Russian Cmd+W".to_owned())?;
            let closed_by = if app
                .mainMenu()
                .is_some_and(|menu| menu.performKeyEquivalent(&close))
            {
                "menu bar"
            } else if settings.performKeyEquivalent(&close) {
                "settings responder"
            } else {
                "nobody"
            };
            pump(0.2);
            let closed = !settings.isVisible();
            if !closed {
                settings.close();
            }
            fixture.close();
            if closed {
                Ok(format!("{opened}; Cmd+W reached the {closed_by}"))
            } else {
                Err(format!("Russian Cmd+W was claimed by {closed_by} but Settings stayed open"))
            }
        },
    );

    report.run(
        "Russian editing shortcuts reach the focused Settings row",
        || {
            let app = NSApplication::sharedApplication(mtm);
            let fixture = Fixture::new(mtm, ctx, "russian-settings-editing");
            let existing: Vec<_> = app
                .windows()
                .iter()
                .map(|window| window.windowNumber())
                .collect();
            send_physical_chord(
                mtm,
                &fixture,
                keys::vk::COMMA,
                "б",
                NSEventModifierFlags::Command,
            )?;
            pump(ACTION_PUMP);
            let settings = app
                .windows()
                .iter()
                .find(|window| {
                    window.isVisible()
                        && !existing.contains(&window.windowNumber())
                        && common::panes(window).is_empty()
                })
                .map(|window| window.retain())
                .ok_or_else(|| "no settings window appeared".to_owned())?;

            let outcome = (|| {
                // Shell tab, Shell command row: a real Control::Text field in the actual
                // settings document, not a standalone RowView probe.
                if !mt_shell::settings_ui::focus_row_for_test(2, 0) {
                    return Err("could not focus the Shell command settings row".to_owned());
                }
                let before = mt_shell::settings_ui::row_draft_for_test(0)
                    .ok_or_else(|| "focused row exposed no draft".to_owned())?;

                let select_all = key_event_for_window(
                    &settings,
                    keys::vk::A,
                    "ф",
                    NSEventModifierFlags::Command,
                )?;
                if !settings.performKeyEquivalent(&select_all) {
                    return Err("Russian Cmd+A was not claimed by Settings".to_owned());
                }
                send_first_responder_key_down(
                    &settings,
                    keys::vk::Q,
                    "q",
                    NSEventModifierFlags::empty(),
                )?;
                let replaced = mt_shell::settings_ui::row_draft_for_test(0);
                if replaced.as_deref() != Some("q") {
                    return Err(format!("Cmd+A did not select the draft: {replaced:?}"));
                }

                let undo = key_event_for_window(
                    &settings,
                    keys::vk::Z,
                    "я",
                    NSEventModifierFlags::Command,
                )?;
                if !settings.performKeyEquivalent(&undo) {
                    return Err("Russian Cmd+Z was not claimed by Settings".to_owned());
                }
                let restored = mt_shell::settings_ui::row_draft_for_test(0);
                if restored.as_deref() != Some(before.as_str()) {
                    return Err(format!(
                        "Cmd+Z restored {restored:?}, expected the original draft {before:?}"
                    ));
                }

                // Escape cancels instead of committing, preserving the user's settings.
                send_first_responder_key_down(
                    &settings,
                    keys::vk::ESCAPE,
                    "\u{1b}",
                    NSEventModifierFlags::empty(),
                )?;
                Ok(
                    "Cmd+A replaced the draft and Cmd+Z restored it through NSWindow routing"
                        .to_owned(),
                )
            })();
            settings.close();
            fixture.close();
            pump(ACTION_PUMP);
            outcome
        },
    );

    report.run(
        "Russian-layout Cmd+N reaches the built New Window menu item",
        || {
            let app = NSApplication::sharedApplication(mtm);
            let fixture = Fixture::new(mtm, ctx, "russian-new-window");
            let existing: Vec<_> = app
                .windows()
                .iter()
                .filter(|window| window.isVisible())
                .map(|window| window.windowNumber())
                .collect();
            let claimed = send_physical_chord(
                mtm,
                &fixture,
                keys::vk::N,
                "т",
                NSEventModifierFlags::Command,
            )?;
            let created = app
                .windows()
                .iter()
                .find(|window| window.isVisible() && !existing.contains(&window.windowNumber()))
                .map(|window| window.retain());
            let result = if let Some(window) = created {
                let has_pane = !common::panes(&window).is_empty();
                window.close();
                if has_pane {
                    Ok(format!("{claimed}; new window has a terminal pane"))
                } else {
                    Err("normalized menu action made a window without a terminal pane".to_owned())
                }
            } else {
                Err(format!("{claimed}; no new visible window appeared"))
            };
            fixture.close();
            result
        },
    );

    report.run(
        "new window reconciles resize and input before async session adoption",
        || {
            let app = NSApplication::sharedApplication(mtm);
            let Some(new_window) = menu_action(&app, "newWindow:") else {
                return Err("the built menu has no newWindow: item".to_owned());
            };
            let fixture = Fixture::new(mtm, ctx, "async-window-source");
            let existing: Vec<_> = app
                .windows()
                .iter()
                .filter(|window| window.isVisible())
                .map(|window| window.windowNumber())
                .collect();
            let _: bool = unsafe {
                app.sendAction_to_from(
                    new_window.action,
                    new_window.target.as_deref(),
                    Some(&*fixture.pane),
                )
            };
            let created = app
                .windows()
                .iter()
                .find(|window| window.isVisible() && !existing.contains(&window.windowNumber()))
                .map(|window| window.retain());
            let Some(window) = created else {
                fixture.close();
                return Err("New Window did not synchronously install its AppKit window".to_owned());
            };
            let Some(pane) = common::panes(&window).into_iter().next() else {
                window.close();
                fixture.close();
                return Err("the new window had no terminal pane".to_owned());
            };
            let created = Fixture { window, pane };
            let outcome = (|| {
                let initial = created.pane.resize_snapshot();
                if initial.session_grid.is_some() {
                    return Err(format!(
                        "the session was already adopted before the action returned: {initial:?}"
                    ));
                }

                // Do not turn the run loop between creation, resize and input. The worker
                // may finish, but its completion cannot be adopted until this callback
                // gives AppKit control back.
                let before_size = created
                    .window
                    .contentView()
                    .map_or(created.window.frame().size, |view| view.bounds().size);
                // Derive the target from the restored size. A fixed target can equal the
                // user's autosaved frame and turn this contract into a legitimate no-op.
                created.window.setContentSize(NSSize::new(
                    before_size.width + 137.0,
                    before_size.height + 88.0,
                ));
                let resized = created.pane.resize_snapshot();
                if resized.grid == initial.grid {
                    let content = created.window.contentView().map(|view| {
                        format!("frame={:?}, bounds={:?}", view.frame(), view.bounds())
                    });
                    return Err(format!(
                        "the pre-adoption window resize did not reach the renderer: initial {}, \
                         resized {}, window frame {:?}, content {content:?}",
                        describe_resize(initial),
                        describe_resize(resized),
                        created.window.frame(),
                    ));
                }
                insert_text(&created.pane, "printf '\\101SYNC-WINDOW:'; stty size\r");
                let expected = format!("ASYNC-WINDOW:{} {}", resized.grid.1, resized.grid.0);
                if !wait_until(5.0, || {
                    let state = created.pane.resize_snapshot();
                    state.session_grid == Some(resized.grid)
                        && created.pane.buffer_occurrences_for_test(&expected) == 1
                }) {
                    return Err(format!(
                        "pre-adoption input/resize did not converge to {expected:?}: {}",
                        describe_resize(created.pane.resize_snapshot())
                    ));
                }

                let grown = live_resize_window(&created, &[NSSize::new(1040.0, 860.0)])?[0];
                insert_text(&created.pane, "printf '\\101SYNC-LIVE:'; stty size\r");
                let live_expected = format!("ASYNC-LIVE:{} {}", grown.grid.1, grown.grid.0);
                if grown.session_grid != Some(grown.grid)
                    || !wait_until(5.0, || {
                        created.pane.buffer_occurrences_for_test(&live_expected) == 1
                    })
                {
                    return Err(format!(
                        "the adopted child did not follow the live resize to {live_expected:?}: {}",
                        describe_resize(created.pane.resize_snapshot())
                    ));
                }
                Ok(format!(
                    "pending {:?} → {:?}, adopted at {:?}, live {:?}",
                    initial.grid, resized.grid, resized.grid, grown.grid
                ))
            })();
            created.close();
            fixture.close();
            outcome
        },
    );

    report.run("new window can close before async session adoption", || {
        let app = NSApplication::sharedApplication(mtm);
        let Some(new_window) = menu_action(&app, "newWindow:") else {
            return Err("the built menu has no newWindow: item".to_owned());
        };
        let process_baseline = live_shells();
        let fixture = Fixture::new(mtm, ctx, "async-close-source");
        let with_fixture = live_shells();
        let visible_baseline = visible_windows(&app);
        let mut pending_closes = 0usize;
        let outcome = (|| {
            for iteration in 0..6 {
                let existing: Vec<_> = app
                    .windows()
                    .iter()
                    .filter(|window| window.isVisible())
                    .map(|window| window.windowNumber())
                    .collect();
                let _: bool = unsafe {
                    app.sendAction_to_from(
                        new_window.action,
                        new_window.target.as_deref(),
                        Some(&*fixture.pane),
                    )
                };
                let Some(window) = app
                    .windows()
                    .iter()
                    .find(|window| window.isVisible() && !existing.contains(&window.windowNumber()))
                    .map(|window| window.retain())
                else {
                    return Err(format!("iteration {iteration} created no visible window"));
                };
                let panes = common::panes(&window);
                if panes.len() != 1 {
                    window.close();
                    return Err(format!(
                        "iteration {iteration} installed {} panes instead of one",
                        panes.len()
                    ));
                }
                if panes[0].resize_snapshot().session_grid.is_none() {
                    pending_closes += 1;
                }
                // Still in the newWindow: call stack: the main run loop has had no chance
                // to deliver the worker completion callback.
                window.close();
                pump(0.03);
            }
            if pending_closes != 6 {
                return Err(format!(
                    "only {pending_closes}/6 windows were closed before adoption"
                ));
            }
            if !wait_until(5.0, || live_shells() <= with_fixture) {
                return Err(format!(
                    "a child outlived a pre-adoption close: {with_fixture} baseline → {}",
                    live_shells()
                ));
            }
            let visible = visible_windows(&app);
            if visible != visible_baseline {
                return Err(format!(
                    "pre-adoption closes leaked windows: {visible_baseline} → {visible}"
                ));
            }
            Ok(format!(
                "closed {pending_closes}/6 pending windows; shells returned to {with_fixture}"
            ))
        })();
        fixture.close();
        let returned = wait_until(3.0, || live_shells() <= process_baseline);
        if outcome.is_ok() && !returned {
            return Err(format!(
                "source fixture shell outlived teardown: {process_baseline} → {}",
                live_shells()
            ));
        }
        outcome
    });

    report.run("new window × 2, then close each", || {
        let app = NSApplication::sharedApplication(mtm);
        let Some(new_window) = menu_action(&app, "newWindow:") else {
            return Err("the built menu has no newWindow: item".to_owned());
        };
        let fixture = Fixture::new(mtm, ctx, "windows");
        let before = visible_windows(&app);
        for _ in 0..2 {
            let _: bool = unsafe {
                app.sendAction_to_from(
                    new_window.action,
                    new_window.target.as_deref(),
                    Some(&*fixture.pane),
                )
            };
            pump(0.4);
        }
        let after = visible_windows(&app);
        for window in app.windows().iter() {
            if window.isVisible() {
                window.close();
            }
        }
        pump(0.5);
        fixture.close();
        let closed = visible_windows(&app);
        let detail = format!("{before} visible windows → {after} → {closed} after closing");
        if after == before + 2 && closed == 0 {
            Ok(detail)
        } else {
            Err(detail)
        }
    });
}

/// Geometry: a programmatic resize, a live-resize pair, and a backing-property change.
/// This is the exact path `7be6630` aborted on, from all three of its callbacks.
fn geometry_scenarios(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    #[cfg(target_arch = "aarch64")]
    const TASK_MANAGER_SCENARIO: &str =
        "task_manager launched after resize and follows later live resizes";
    #[cfg(target_arch = "aarch64")]
    match task_manager_binary() {
        None => report.skip(
            TASK_MANAGER_SCENARIO,
            "no task_manager fixture binary (see tests/fixtures/README.md)",
        ),
        Some(binary) => report.run(TASK_MANAGER_SCENARIO, || {
            let fixture = Fixture::new(mtm, ctx, "geometry-task-manager");
            let mut scratch = None;
            let outcome = (|| {
                let before = settled_resize(&fixture.pane)?;
                let after = live_resize_window(&fixture, &[NSSize::new(900.0, 840.0)])?[0];
                if after.grid.1 <= before.grid.1 {
                    return Err(format!(
                        "live resize did not grow the grid: {:?} → {:?}",
                        before.grid, after.grid
                    ));
                }

                let path = start_task_manager(&fixture.pane, &binary)?;
                scratch = Some(path.clone());
                let pre_exec_size = std::fs::read_to_string(path.join("pre-exec-size"))
                    .map_err(|error| format!("could not read task_manager pre-exec size: {error}"))?;
                let expected_pre_exec = format!("{} {}", after.grid.1, after.grid.0);
                if pre_exec_size.trim() != expected_pre_exec {
                    return Err(format!(
                        "task_manager launched with PTY size {:?}, expected {expected_pre_exec:?}",
                        pre_exec_size.trim()
                    ));
                }
                let running = settled_resize(&fixture.pane)?;
                let last_row = running.grid.1.saturating_sub(1);
                let filled = wait_until(3.0, || {
                    fixture
                        .pane
                        .select_line_for_test(last_row)
                        .is_some_and(|line| line.contains("[a] Add"))
                });
                if !filled {
                    let footer = fixture
                        .pane
                        .select_line_for_test(last_row)
                        .unwrap_or_default();
                    let actual_footer_row = (0..running.grid.1).find(|row| {
                        fixture
                            .pane
                            .select_line_for_test(*row)
                            .is_some_and(|line| line.contains("[a] Add"))
                    });
                    let pre_exec_size = std::fs::read_to_string(path.join("pre-exec-size"))
                        .unwrap_or_else(|error| format!("unavailable: {error}"));
                    return Err(format!(
                        "task_manager kept its old PTY height after {:?} → {:?}; pre-exec stty was {pre_exec_size:?}, footer stayed on row {actual_footer_row:?}, row {last_row} was {footer:?}",
                        before.grid, running.grid
                    ));
                }

                let shrunk =
                    live_resize_window(&fixture, &[NSSize::new(720.0, 480.0)])?[0];
                if !shrunk.alternate
                    || shrunk.session_grid != Some(shrunk.grid)
                    || !wait_until(3.0, || {
                        last_row_contains(&fixture.pane, shrunk.grid, "[a] Add")
                    })
                {
                    return Err(format!(
                        "task_manager did not fill the shrunken live grid: {}",
                        describe_resize(shrunk)
                    ));
                }
                let grown =
                    live_resize_window(&fixture, &[NSSize::new(1060.0, 900.0)])?[0];
                if !grown.alternate
                    || grown.session_grid != Some(grown.grid)
                    || !wait_until(3.0, || {
                        last_row_contains(&fixture.pane, grown.grid, "[a] Add")
                    })
                {
                    return Err(format!(
                        "task_manager did not fill the grown live grid: {}",
                        describe_resize(grown)
                    ));
                }
                if !(shrunk.grid.0 < running.grid.0
                    && shrunk.grid.1 < running.grid.1
                    && grown.grid.0 > shrunk.grid.0
                    && grown.grid.1 > shrunk.grid.1)
                {
                    return Err(format!(
                        "task_manager resize matrix did not shrink then grow: {:?} → {:?} → {:?}",
                        running.grid, shrunk.grid, grown.grid
                    ));
                }
                stop_task_manager(&fixture.pane, &path)?;
                scratch = None;
                Ok(format!(
                    "pre-launch resize {:?} → {:?}, then task_manager filled live grids {:?} → {:?}",
                    before.grid, running.grid, shrunk.grid, grown.grid
                ))
            })();
            if let Some(path) = scratch {
                let _ = stop_task_manager(&fixture.pane, &path);
            }
            fixture.close();
            outcome
        }),
    }

    report.run(
        "Neovim launched after resize and follows later live resizes",
        || {
            let fixture = Fixture::new(mtm, ctx, "geometry-nvim");
            let mut scratch = None;
            let outcome = (|| {
                let before = settled_resize(&fixture.pane)?;
                let pre_launch =
                    live_resize_window(&fixture, &[NSSize::new(900.0, 840.0)])?[0];
                if pre_launch.grid.1 <= before.grid.1 {
                    return Err(format!(
                        "pre-Neovim resize did not grow the grid: {:?} → {:?}",
                        before.grid, pre_launch.grid
                    ));
                }

                let path = start_nvim(&fixture.pane)?;
                scratch = Some(path.clone());
                let pre_exec_size = std::fs::read_to_string(path.join("pre-exec-size"))
                    .map_err(|error| format!("could not read Neovim pre-exec size: {error}"))?;
                let expected_pre_exec = format!("{} {}", pre_launch.grid.1, pre_launch.grid.0);
                if pre_exec_size.trim() != expected_pre_exec {
                    return Err(format!(
                        "Neovim launched with PTY size {:?}, expected {expected_pre_exec:?}",
                        pre_exec_size.trim()
                    ));
                }

                let running = settled_resize(&fixture.pane)?;
                let initial_marker = nvim_marker(running.grid);
                if !running.alternate
                    || !last_row_contains(&fixture.pane, running.grid, &initial_marker)
                {
                    return Err(format!(
                        "Neovim did not fill its post-launch grid with {initial_marker:?}: {}",
                        describe_resize(running)
                    ));
                }

                let shrunk =
                    live_resize_window(&fixture, &[NSSize::new(720.0, 480.0)])?[0];
                let shrunk_marker = nvim_marker(shrunk.grid);
                if !shrunk.alternate
                    || shrunk.session_grid != Some(shrunk.grid)
                    || !wait_until(3.0, || {
                        last_row_contains(&fixture.pane, shrunk.grid, &shrunk_marker)
                    })
                {
                    return Err(format!(
                        "Neovim did not redraw {shrunk_marker:?} on the shrunken last row: {}",
                        describe_resize(shrunk)
                    ));
                }

                let grown =
                    live_resize_window(&fixture, &[NSSize::new(1060.0, 900.0)])?[0];
                let grown_marker = nvim_marker(grown.grid);
                if !grown.alternate
                    || grown.session_grid != Some(grown.grid)
                    || !wait_until(3.0, || {
                        last_row_contains(&fixture.pane, grown.grid, &grown_marker)
                    })
                {
                    return Err(format!(
                        "Neovim did not redraw {grown_marker:?} on the grown last row: {}",
                        describe_resize(grown)
                    ));
                }
                if !(shrunk.grid.0 < running.grid.0
                    && shrunk.grid.1 < running.grid.1
                    && grown.grid.0 > shrunk.grid.0
                    && grown.grid.1 > shrunk.grid.1)
                {
                    return Err(format!(
                        "Neovim resize matrix did not shrink then grow: {:?} → {:?} → {:?}",
                        running.grid, shrunk.grid, grown.grid
                    ));
                }

                stop_nvim(&fixture.pane, &path)?;
                scratch = None;
                Ok(format!(
                    "pre-launch resize {:?} → {:?}, then Neovim reported {:?} → {:?} on the last row",
                    before.grid, running.grid, shrunk.grid, grown.grid
                ))
            })();
            if let Some(path) = scratch {
                let _ = stop_nvim(&fixture.pane, &path);
            }
            fixture.close();
            outcome
        },
    );

    report.run(
        "resize shell buffer vertically: shrink, grow, restore",
        || {
            let fixture = Fixture::new(mtm, ctx, "geometry");
            let outcome = (|| {
                let baseline = fill_shell_buffer(&fixture.pane)?;
                let short = resize_window(&fixture, NSSize::new(900.0, 340.0))?[0];
                let tall = resize_window(&fixture, NSSize::new(900.0, 840.0))?[0];
                let restored = resize_window(&fixture, NSSize::new(900.0, 600.0))?[0];
                if short.grid.0 != baseline.grid.0
                    || tall.grid.0 != baseline.grid.0
                    || restored.grid.0 != baseline.grid.0
                {
                    return Err(format!(
                        "a height-only resize changed columns: {:?} → {:?} → {:?} → {:?}",
                        baseline.grid, short.grid, tall.grid, restored.grid
                    ));
                }
                if !(short.grid.1 < baseline.grid.1
                    && tall.grid.1 > baseline.grid.1
                    && restored.grid == baseline.grid)
                {
                    return Err(format!(
                        "rows did not shrink/grow/restore: {:?} → {:?} → {:?} → {:?}",
                        baseline.grid, short.grid, tall.grid, restored.grid
                    ));
                }
                if [short, tall, restored]
                    .iter()
                    .any(|state| state.scrollback <= usize::from(state.grid.1))
                {
                    return Err("the full shell buffer disappeared during a vertical resize".into());
                }
                Ok(format!(
                    "grid {:?} → {:?} → {:?} → {:?}; history stayed full",
                    baseline.grid, short.grid, tall.grid, restored.grid
                ))
            })();
            fixture.close();
            outcome
        },
    );

    report.run(
        "resize shell buffer horizontally: narrow, widen, restore",
        || {
            let fixture = Fixture::new(mtm, ctx, "geometry");
            let outcome = (|| {
                let baseline = fill_shell_buffer(&fixture.pane)?;
                let narrow = resize_window(&fixture, NSSize::new(520.0, 600.0))?[0];
                let wide = resize_window(&fixture, NSSize::new(1260.0, 600.0))?[0];
                let restored = resize_window(&fixture, NSSize::new(900.0, 600.0))?[0];
                if !(narrow.grid.0 < baseline.grid.0
                    && wide.grid.0 > baseline.grid.0
                    && restored.grid == baseline.grid)
                {
                    return Err(format!(
                        "columns did not narrow/widen/restore: {:?} → {:?} → {:?} → {:?}",
                        baseline.grid, narrow.grid, wide.grid, restored.grid
                    ));
                }
                if narrow.grid.1 != baseline.grid.1
                    || wide.grid.1 != baseline.grid.1
                    || restored.grid.1 != baseline.grid.1
                {
                    return Err(format!(
                        "a width-only resize changed rows: {:?} → {:?} → {:?} → {:?}",
                        baseline.grid, narrow.grid, wide.grid, restored.grid
                    ));
                }
                if [narrow, wide, restored]
                    .iter()
                    .any(|state| state.scrollback <= usize::from(state.grid.1))
                {
                    return Err("the full shell buffer disappeared during reflow".into());
                }
                Ok(format!(
                    "grid {:?} → {:?} → {:?} → {:?}; layer, renderer and PTY agreed",
                    baseline.grid, narrow.grid, wide.grid, restored.grid
                ))
            })();
            fixture.close();
            outcome
        },
    );

    report.run(
        "resize a full shell buffer with an active selection",
        || {
            let fixture = Fixture::new(mtm, ctx, "geometry-selection");
            let outcome = (|| {
                let baseline = fill_shell_buffer(&fixture.pane)?;
                let row = baseline.grid.1 / 2;
                let selected = fixture
                    .pane
                    .select_line_for_test(row)
                    .ok_or_else(|| format!("row {row} had no text to select"))?;
                let normalized = selected.replace('\n', "");
                if !normalized.starts_with("resize-buffer-") {
                    return Err(format!("the selected fixture row was {selected:?}"));
                }

                let vertical = resize_window(&fixture, NSSize::new(900.0, 780.0))?[0];
                let after_vertical = fixture
                    .pane
                    .selected_text_for_test()
                    .ok_or_else(|| "vertical resize cleared the selection".to_owned())?;
                let narrow = resize_window(&fixture, NSSize::new(520.0, 780.0))?[0];
                let after_narrow = fixture
                    .pane
                    .selected_text_for_test()
                    .ok_or_else(|| "horizontal reflow cleared the selection".to_owned())?;
                let restored = resize_window(&fixture, NSSize::new(900.0, 600.0))?[0];
                let after_restore = fixture
                    .pane
                    .selected_text_for_test()
                    .ok_or_else(|| "restoring the window cleared the selection".to_owned())?;
                for (stage, text) in [
                    ("vertical", after_vertical),
                    ("narrow", after_narrow),
                    ("restore", after_restore),
                ] {
                    if text.replace('\n', "") != normalized {
                        return Err(format!(
                            "{stage} resize moved the selection onto different text: {text:?}"
                        ));
                    }
                }
                if vertical.grid.0 != baseline.grid.0
                    || narrow.grid.0 >= vertical.grid.0
                    || restored.grid != baseline.grid
                {
                    return Err(format!(
                        "selection scenario did not exercise both axes: {:?} → {:?} → {:?} → {:?}",
                        baseline.grid, vertical.grid, narrow.grid, restored.grid
                    ));
                }
                Ok(format!(
                    "{} selected characters survived grids {:?} → {:?} → {:?} → {:?}",
                    normalized.chars().count(),
                    baseline.grid,
                    vertical.grid,
                    narrow.grid,
                    restored.grid
                ))
            })();
            fixture.close();
            outcome
        },
    );

    report.run("resize shell while scrolled back", || {
        let fixture = Fixture::new(mtm, ctx, "geometry");
        let outcome = (|| {
            let baseline = fill_shell_buffer(&fixture.pane)?;
            fixture.pane.scroll_history_for_test(30.0);
            let scrolled = wait_until(2.0, || fixture.pane.resize_snapshot().view_offset > 0);
            if !scrolled {
                return Err(format!(
                    "the viewport did not leave the bottom: {}",
                    describe_resize(fixture.pane.resize_snapshot())
                ));
            }
            let before = settled_resize(&fixture.pane)?;
            let taller = resize_window(&fixture, NSSize::new(900.0, 820.0))?[0];
            let narrower = resize_window(&fixture, NSSize::new(610.0, 820.0))?[0];
            if taller.view_offset == 0 || narrower.view_offset == 0 {
                return Err(format!(
                    "resize snapped a deep history view to the bottom: {} / {}",
                    describe_resize(taller),
                    describe_resize(narrower)
                ));
            }
            if taller.grid.1 <= baseline.grid.1 || narrower.grid.0 >= taller.grid.0 {
                return Err(format!(
                    "the requested axes did not move: {:?} → {:?} → {:?}",
                    before.grid, taller.grid, narrower.grid
                ));
            }
            Ok(format!(
                "view offset {} → {} → {}, bounded by histories {} and {}",
                before.view_offset,
                taller.view_offset,
                narrower.view_offset,
                taller.scrollback,
                narrower.scrollback
            ))
        })();
        fixture.close();
        outcome
    });

    report.run(
        "scroll after axis resizes moves content, not the viewport edge",
        || {
            let fixture = Fixture::new(mtm, ctx, "geometry-scroll-after-resize");
            let outcome = (|| {
                fill_shell_buffer(&fixture.pane)?;
                // Exercise the sparse-screen geometry without ED 3. A real `clear` emits E3
                // for metalterm and correctly deletes scrollback; this probe deliberately
                // keeps the transcript while ED 2 disconnects the sparse live screen from it,
                // leaving the bottom-anchor gap where the clip used to travel over text.
                insert_text(
                    &fixture.pane,
                    "printf '\\033[2J\\033[HSPARSE-CODEX-VIEW\\r\\n'\r",
                );
                if !wait_until(3.0, || {
                    let state = fixture.pane.resize_snapshot();
                    state.scrollback > usize::from(state.grid.1) * 2
                        && state.anchor_blank_pixels > state.cell_height_pixels * 2.0
                }) {
                    return Err(format!(
                        "ED 2 did not produce the sparse Codex viewport shape: {}",
                        describe_resize(fixture.pane.resize_snapshot())
                    ));
                }

                let check_scroll = |stage: &str, pane: &TerminalView| -> Result<f64, String> {
                    let mut before = pane.resize_snapshot();
                    if before.anchor_blank_pixels <= before.cell_height_pixels * 2.0 {
                        return Err(format!(
                            "{stage}: resize lost the sparse anchor gap: {}",
                            describe_resize(before)
                        ));
                    }
                    let clip = before.feed_clip_pixels;
                    let mut travelled = 0.0;
                    const STEP: f64 = 0.25;
                    for direction in [STEP, -STEP] {
                        for index in 0..16 {
                            if !pane.scroll_history_for_test(direction) {
                                return Err(format!(
                                    "{stage}: scroll {direction:+.2} stopped at step {index}: {}",
                                    describe_resize(pane.resize_snapshot())
                                ));
                            }
                            let after = pane.resize_snapshot();
                            let gesture = after.scroll_position - before.scroll_position;
                            let picture =
                                after.content_origin_pixels - before.content_origin_pixels;
                            let expected = direction * after.cell_height_pixels;
                            if (gesture - direction).abs() > 0.01
                                || (picture - expected).abs() > 1.0
                            {
                                return Err(format!(
                                    "{stage}: requested {direction:+.2} rows, gesture moved \
                                 {gesture:+.2}, content moved {picture:.1}px (expected \
                                 {expected:.1}); the clip is moving over stationary content"
                                ));
                            }
                            if after.feed_clip_pixels != clip {
                                return Err(format!(
                                    "{stage}: feed clip moved {:?} → {:?} during scroll",
                                    clip, after.feed_clip_pixels
                                ));
                            }
                            if direction > 0.0 {
                                travelled += picture;
                            }
                            before = after;
                        }
                    }
                    Ok(travelled)
                };

                resize_window(&fixture, NSSize::new(560.0, 760.0))?;
                let narrow_tall = check_scroll("narrow+tall", &fixture.pane)?;

                resize_window(&fixture, NSSize::new(1040.0, 390.0))?;
                let wide_short = check_scroll("wide+short", &fixture.pane)?;
                Ok(format!(
                    "16 quarter-row steps each way moved content {:.0}px after narrow/tall \
                 and {:.0}px after wide/short resize; clip stayed fixed",
                    narrow_tall, wide_short
                ))
            })();
            fixture.close();
            outcome
        },
    );

    report.run("rapid live resize over odd widths and heights", || {
        let fixture = Fixture::new(mtm, ctx, "geometry");
        let outcome = (|| {
            let baseline = fill_shell_buffer(&fixture.pane)?;
            let pane: &objc2_app_kit::NSView = &fixture.pane;
            unsafe {
                let _: () = objc2::msg_send![pane, viewWillStartLiveResize];
            }
            let sizes = [
                NSSize::new(847.0, 577.0),
                NSSize::new(731.0, 509.0),
                NSSize::new(965.0, 641.0),
                NSSize::new(683.0, 455.0),
                NSSize::new(1091.0, 713.0),
                NSSize::new(777.0, 533.0),
                NSSize::new(1003.0, 677.0),
                NSSize::new(901.0, 601.0),
            ];
            let mut grids = Vec::new();
            let mut drag_error = None;
            for size in sizes {
                match resize_window(&fixture, size) {
                    Ok(states) => grids.push(states[0].grid),
                    Err(error) => {
                        drag_error = Some(error);
                        break;
                    }
                }
            }
            unsafe {
                let _: () = objc2::msg_send![pane, viewDidEndLiveResize];
            }
            pump(0.6);
            if let Some(error) = drag_error {
                return Err(error);
            }
            grids.sort_unstable();
            grids.dedup();
            let after = settled_resize(&fixture.pane)?;
            if grids.len() < 6 {
                return Err(format!(
                    "the drag reached only {} distinct grids: {grids:?}",
                    grids.len()
                ));
            }
            if after.display_ticks <= baseline.display_ticks {
                return Err(format!(
                    "the display link did not resume after the drag: {} → {}",
                    describe_resize(baseline),
                    describe_resize(after)
                ));
            }
            Ok(format!(
                "{} distinct grids; display link resumed at frames {}/{}",
                grids.len(),
                after.submitted_frames,
                after.display_ticks
            ))
        })();
        fixture.close();
        outcome
    });

    report.run("resize both axes with a split and two live PTYs", || {
        let fixture = Fixture::new(mtm, ctx, "geometry");
        let outcome = (|| {
            let _: () = unsafe {
                objc2::msg_send![&*fixture.pane, splitRight: std::ptr::null::<AnyObject>()]
            };
            pump(0.4);
            if fixture.panes().len() != 2 {
                return Err(format!(
                    "the split produced {} panes",
                    fixture.panes().len()
                ));
            }
            let baseline = resize_window(&fixture, NSSize::new(900.0, 600.0))?;
            fill_shell_buffer(&fixture.pane)?;
            let narrow = resize_window(&fixture, NSSize::new(640.0, 600.0))?;
            let short = resize_window(&fixture, NSSize::new(640.0, 390.0))?;
            let large = resize_window(&fixture, NSSize::new(1180.0, 790.0))?;
            let odd = resize_window(&fixture, NSSize::new(733.0, 517.0))?;
            if [
                baseline.len(),
                narrow.len(),
                short.len(),
                large.len(),
                odd.len(),
            ] != [2, 2, 2, 2, 2]
            {
                return Err("a pane disappeared during split resize".into());
            }
            for index in 0..2 {
                if !(narrow[index].grid.0 < baseline[index].grid.0
                    && short[index].grid.1 < narrow[index].grid.1
                    && large[index].grid.0 > short[index].grid.0
                    && large[index].grid.1 > short[index].grid.1)
                {
                    return Err(format!(
                        "pane {index} did not follow both axes: {:?} → {:?} → {:?} → {:?}",
                        baseline[index].grid,
                        narrow[index].grid,
                        short[index].grid,
                        large[index].grid
                    ));
                }
            }
            Ok(format!(
                "two panes stayed synchronized; final odd-size grids {:?}",
                odd.iter().map(|state| state.grid).collect::<Vec<_>>()
            ))
        })();
        fixture.close();
        outcome
    });

    report.run("TUI gets SIGWINCH across axis and live resizes, then restores shell", || {
        let fixture = Fixture::new(mtm, ctx, "geometry-tui");
        let mut report_path = None;
        let outcome = (|| {
            let shell = fill_shell_buffer(&fixture.pane)?;
            let path = start_resize_tui(&fixture.pane)?;
            report_path = Some(path.clone());
            let entered = settled_resize(&fixture.pane)?;
            if !entered.alternate {
                return Err("the resize program is not on the alternate screen".into());
            }

            let mut grids = Vec::new();
            for size in [
                NSSize::new(540.0, 600.0),
                NSSize::new(540.0, 360.0),
                NSSize::new(1033.0, 733.0),
            ] {
                let state = resize_window(&fixture, size)?[0];
                if !state.alternate {
                    return Err(format!("TUI left during resize: {}", describe_resize(state)));
                }
                if !wait_until(3.0, || tui_saw_grid(&path, state.grid)) {
                    return Err(format!(
                        "TUI did not report SIGWINCH for grid {:?}; records {:?}",
                        state.grid,
                        tui_records(&path)
                    ));
                }
                grids.push(state.grid);
            }
            if !(grids[0].0 < entered.grid.0
                && grids[1].1 < grids[0].1
                && grids[2].0 > grids[1].0
                && grids[2].1 > grids[1].1)
            {
                return Err(format!("TUI axis matrix did not move as requested: {grids:?}"));
            }

            let pane: &objc2_app_kit::NSView = &fixture.pane;
            unsafe {
                let _: () = objc2::msg_send![pane, viewWillStartLiveResize];
            }
            let live_sizes = [
                NSSize::new(701.0, 421.0),
                NSSize::new(769.0, 469.0),
                NSSize::new(837.0, 517.0),
                NSSize::new(905.0, 565.0),
                NSSize::new(973.0, 613.0),
                NSSize::new(1041.0, 661.0),
            ];
            let records_before_live = tui_records(&path).len();
            let mut records_seen = records_before_live;
            let mut live_grids = Vec::new();
            let mut live_error = None;
            for size in live_sizes {
                match resize_window(&fixture, size) {
                    Ok(states) => {
                        let state = states[0];
                        if !state.alternate || state.session_grid != Some(state.grid) {
                            live_error = Some(format!(
                                "local TUI grid did not follow live grid {:?}: {}; records {:?}",
                                state.grid,
                                describe_resize(state),
                                tui_records(&path)
                            ));
                            break;
                        }
                        if !wait_until(3.0, || {
                            let records = tui_records(&path);
                            records.len() > records_seen
                                && records.last().is_some_and(|(_, rows, cols)| {
                                    (*cols, *rows) == state.grid
                                })
                        }) {
                            live_error = Some(format!(
                                "the alternate-screen child did not redraw live grid {:?}; records {:?}",
                                state.grid,
                                tui_records(&path)
                            ));
                            break;
                        }
                        records_seen = tui_records(&path).len();
                        live_grids.push(state.grid);
                    }
                    Err(error) => {
                        live_error = Some(error);
                        break;
                    }
                }
            }
            unsafe {
                let _: () = objc2::msg_send![pane, viewDidEndLiveResize];
            }
            if let Some(error) = live_error {
                return Err(error);
            }
            live_grids.sort_unstable();
            live_grids.dedup();
            if live_grids.len() != live_sizes.len() {
                return Err(format!(
                    "live TUI drag reached only {} distinct grids: {live_grids:?}",
                    live_grids.len()
                ));
            }
            let final_grid = *live_grids.last().expect("the live drag had no grids");
            // Every distinct live grid already reached the alternate-screen child. The
            // final same-size TIOCSWINSZ may produce one last SIGWINCH or be coalesced by
            // the kernel; either is valid, but a redraw burst is not.
            if !wait_until(3.0, || {
                let records = tui_records(&path);
                (records.len() == records_seen || records.len() == records_seen + 1)
                    && records.last().is_some_and(|(_, rows, cols)| {
                        (*cols, *rows) == final_grid
                    })
            }) {
                return Err(format!(
                    "mouse-up redrew the settled grid {final_grid:?} more than once; records {:?}",
                    tui_records(&path)
                ));
            }

            let restored = stop_resize_tui(&fixture.pane, &path)?;
            if restored.alternate
                || restored.scrollback <= usize::from(restored.grid.1) * 2
                || shell.scrollback <= usize::from(shell.grid.1) * 2
            {
                return Err(format!(
                    "the full primary buffer was not restored after TUI exit: {}",
                    describe_resize(restored)
                ));
            }
            Ok(format!(
                "3 discrete grids and {} live grids reached the TUI; mouse-up caused at most one settled redraw; shell history {} restored",
                live_grids.len(), restored.scrollback
            ))
        })();
        if let Some(path) = &report_path {
            let _ = std::fs::remove_file(path);
        }
        fixture.close();
        outcome
    });

    report.run("Codex primary redraw stays single across released narrow/wide cycles", || {
        let fixture = Fixture::new(mtm, ctx, "geometry-codex-primary");
        let mut report_path = None;
        let outcome = (|| {
            resize_window(&fixture, NSSize::new(900.0, 600.0))?;
            let path = start_codex_resize_fixture(&fixture.pane)?;
            report_path = Some(path.clone());
            let records_before = tui_records(&path).len();

            let endpoints = [
                NSSize::new(420.0, 600.0),
                NSSize::new(1120.0, 600.0),
                NSSize::new(420.0, 600.0),
                NSSize::new(1120.0, 600.0),
                NSSize::new(420.0, 600.0),
                NSSize::new(1120.0, 600.0),
                NSSize::new(420.0, 600.0),
                NSSize::new(1120.0, 600.0),
            ];
            let mut grids = Vec::new();
            let pane: &objc2_app_kit::NSView = &fixture.pane;
            for (step, size) in endpoints.into_iter().enumerate() {
                unsafe {
                    let _: () = objc2::msg_send![pane, viewWillStartLiveResize];
                }
                let state = resize_window(&fixture, size)?[0];
                grids.push(state.grid);
                let records_during_live = tui_records(&path);
                if records_during_live.len() != records_before + step {
                    unsafe {
                        let _: () = objc2::msg_send![pane, viewDidEndLiveResize];
                    }
                    return Err(format!(
                        "endpoint {step} redrew before mouse-up: records {records_during_live:?}"
                    ));
                }
                unsafe {
                    let _: () = objc2::msg_send![pane, viewDidEndLiveResize];
                }
                let expected_records = records_before + step + 1;
                let settled = wait_until(5.0, || {
                    let records = tui_records(&path);
                    records.len() == expected_records
                        && records.last().is_some_and(|(_, rows, cols)| {
                            (*cols, *rows) == state.grid
                        })
                        && fixture
                            .pane
                            .buffer_occurrences_for_test(CODEX_RESIZE_MARKER)
                            == 1
                });
                if !settled {
                    return Err(format!(
                        "endpoint {step} at {:?} left {} Codex blocks; records {:?}",
                        state.grid,
                        fixture
                            .pane
                            .buffer_occurrences_for_test(CODEX_RESIZE_MARKER),
                        tui_records(&path)
                    ));
                }
            }
            stop_codex_resize_fixture(&fixture.pane, &path)?;
            Ok(format!(
                "{} released narrow/wide endpoints each kept one block and one redraw",
                grids.len()
            ))
        })();
        if let Some(path) = &report_path {
            let _ = std::fs::remove_file(path);
        }
        fixture.close();
        outcome
    });

    report.run("backing properties change", || {
        let fixture = Fixture::new(mtm, ctx, "geometry");
        let outcome = (|| {
            let before = settled_resize(&fixture.pane)?;
            let pane: &objc2_app_kit::NSView = &fixture.pane;
            unsafe {
                let _: () = objc2::msg_send![pane, viewDidChangeBackingProperties];
            }
            pump(0.3);
            let after = settled_resize(&fixture.pane)?;
            Ok(format!(
                "scale {:.0}x, layer {:?}, grid {:?}, frames {}/{} → {}/{}",
                after.backing_scale,
                after.drawable_pixels,
                after.grid,
                before.submitted_frames,
                before.display_ticks,
                after.submitted_frames,
                after.display_ticks
            ))
        })();
        fixture.close();
        outcome
    });
}

// ---------------------------------------------------------------- main

#[cfg(debug_assertions)]
#[path = "e2e/lift_contention.rs"]
mod lift_contention;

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
            println!("e2e: test");
        }
        return;
    }
    let mtm = MainThreadMarker::new().expect("main thread");
    install_panic_recorder();
    // This executable is one process and therefore needs one deterministic store. Never
    // read or write the developer's real settings, and keep close-routing scenarios out
    // of an offscreen confirmation sheet; close-policy behavior has its own tests.
    let mut settings = mt_core::settings::Settings::default();
    settings.set(
        mt_core::settings::Field::WindowConfirmClose,
        &mt_core::settings::Value::Text(String::from("never")),
    );
    mt_gpu::settings_store::replace_for_tests(settings);
    #[cfg(debug_assertions)]
    mt_shell::settings_ui::open_compact_for_tests();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let mut report = Report::default();
    // Least destructive first: the sweeps rebuild their own fixture per item, and the
    // scenarios that close whole tab groups go last so a cascade cannot reach a window an
    // earlier scenario still expects.
    keyboard_repeat_scenario(mtm, &ctx, &mut report);
    layout_independent_shortcut_scenarios(mtm, &ctx, &mut report);
    geometry_scenarios(mtm, &ctx, &mut report);
    split_scenarios(mtm, &ctx, &mut report);
    chord_sweep(mtm, &ctx, &mut report);
    menu_sweep(mtm, &ctx, &mut report);
    window_scenarios(mtm, &ctx, &mut report);
    tab_scenarios(mtm, &ctx, &mut report);
    #[cfg(debug_assertions)]
    lift_contention::lift_contention_scenarios(mtm, &ctx, &mut report);

    report.write_and_exit();
}
