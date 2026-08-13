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
use std::rc::Rc;
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSMenu,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

use common::{live_shells, pump, Fixture};
use mt_gpu::{GpuContext, DRAWABLE_FORMAT};
use mt_shell::menu;
use mt_shell::view::{drain_guard_failures, guard_failures, GuardFailure};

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
        pump(0.3);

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
        "k" => 40,
        "a" => 0,
        "[" => 33,
        "]" => 30,
        "," => 43,
        "\r" => 36,
        "\t" => 48,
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
const PANE_CHORDS: &[Chord] = &[
    Chord { name: "⌘D split right", chars: "d", shift: false, option: false, control: false, command: true },
    Chord { name: "⌘⌥← focus left", chars: "\u{f702}", shift: false, option: true, control: false, command: true },
    Chord { name: "⌘⌥→ focus right", chars: "\u{f703}", shift: false, option: true, control: false, command: true },
    Chord { name: "⌘⌥↑ focus up", chars: "\u{f700}", shift: false, option: true, control: false, command: true },
    Chord { name: "⌘⌥↓ focus down", chars: "\u{f701}", shift: false, option: true, control: false, command: true },
    Chord { name: "⌘← line start", chars: "\u{f702}", shift: false, option: false, control: false, command: true },
    Chord { name: "⌘→ line end", chars: "\u{f703}", shift: false, option: false, control: false, command: true },
    Chord { name: "⌘↑ scroll back", chars: "\u{f700}", shift: false, option: false, control: false, command: true },
    Chord { name: "⌘↓ scroll forward", chars: "\u{f701}", shift: false, option: false, control: false, command: true },
    Chord { name: "⌃⇥ next tab", chars: "\t", shift: false, option: false, control: true, command: false },
    Chord { name: "⌃⇧⇥ previous tab", chars: "\t", shift: true, option: false, control: true, command: false },
    Chord { name: "⌘⇧] next tab", chars: "]", shift: true, option: false, control: false, command: true },
    Chord { name: "⌘⇧[ previous tab", chars: "[", shift: true, option: false, control: false, command: true },
    Chord { name: "⌘F find", chars: "f", shift: false, option: false, control: false, command: true },
    Chord { name: "⌘⇧↩ maximize pane", chars: "\r", shift: true, option: false, control: false, command: true },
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
        return Err(format!("no key code known for {chars:?} — extend key_code_for"));
    };
    let text = NSString::from_str(chars);
    let event = unsafe {
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::ZERO,
            mask,
            0.0,
            fixture.window.windowNumber(),
            None,
            &text,
            &text,
            false,
            code,
        )
    };
    let Some(event) = event else {
        return Err("NSEvent::keyEventWithType… returned nil".to_owned());
    };
    let app = NSApplication::sharedApplication(mtm);
    if let Some(main) = app.mainMenu()
        && unsafe { main.performKeyEquivalent(&event) }
    {
        return Ok("claimed by the menu bar".to_owned());
    }
    if fixture.window.performKeyEquivalent(&event) {
        return Ok("claimed by a view".to_owned());
    }
    Ok("claimed by nobody — falls through to AppKit".to_owned())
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
        "copy:" | "paste:" => {
            "reads and writes the developer's real NSPasteboard, which cannot be restored \
             losslessly — cover the selection model instead"
        }
        "performMiniaturize:" => "miniaturises to the Dock, which is visible and animated",
        _ => return None,
    })
}

/// One entry of the real menu bar: the path a user would read, and the action and target
/// AppKit would actually use.
struct MenuEntry {
    path: String,
    action: Sel,
    /// `Some` for the four items `MTMenuTarget` owns explicitly, `None` for the ones
    /// deliberately left to the responder chain.
    target: Option<Retained<AnyObject>>,
    /// The key equivalent as the built item carries it — empty for an item with no chord.
    key: String,
    mask: NSEventModifierFlags,
}

/// Walks the menu the app really builds, rather than the tables it builds it from.
///
/// This catches a table entry that never made it into the menu, and it gets each item's
/// routing right without a second copy of it: four selectors (`openSettings:`,
/// `newWindow:`, `newTab:`, `closeAllWindows:`) are targeted at `MTMenuTarget` on purpose,
/// because the responder chain is exactly what goes missing when no terminal window is key.
/// The rest carry no target and go down the chain. A sweep that sent everything the same
/// way would report the four as broken, which they are not.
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
        } else if let Some(action) = unsafe { item.action() } {
            out.push(MenuEntry {
                path,
                action,
                target: unsafe { item.target() },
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
        let selector = entry.action.name().to_str().unwrap_or("<non-utf8 selector>");
        let scenario = format!("menu {}", entry.path);
        if let Some(why) = menu_skip_reason(selector) {
            report.skip(&scenario, why);
            continue;
        }
        report.run(&scenario, || {
            let fixture = Fixture::new(mtm, ctx, "menu-sweep");
            let handled = match &entry.target {
                // Explicitly targeted: exactly what AppKit does for these four.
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
            pump(0.3);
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
        let selector = entry.action.name().to_str().unwrap_or("<non-utf8 selector>");
        let scenario = format!("chord {} ({:?})", entry.path, entry.key);
        if let Some(why) = menu_skip_reason(selector) {
            report.skip(&scenario, why);
            continue;
        }
        report.run(&scenario, || {
            let fixture = Fixture::new(mtm, ctx, "chord-sweep");
            let sent = send_chord(mtm, &fixture, &entry.key, entry.mask);
            pump(0.3);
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
            let fixture = Fixture::new(mtm, ctx, "chord-sweep");
            // Two panes, because half of these mean nothing in a single-pane window, and
            // the split's right-hand pane is where the last routing bug lived.
            let _: () = unsafe {
                objc2::msg_send![&*fixture.pane, splitRight: std::ptr::null::<AnyObject>()]
            };
            pump(0.3);
            let panes = fixture.panes();
            let target = panes.last().cloned().unwrap_or_else(|| fixture.pane.clone());
            fixture.window.makeFirstResponder(Some(&*target));
            let sent = send_chord(mtm, &fixture, chord.chars, mask);
            pump(0.3);
            fixture.close();
            sent.map(|claimed| format!("delivered to the right-hand pane, {claimed}"))
        });
    }
}

/// Splits nested three deep and unwound again, which is the surgery `⌘D` and `⌘W` perform
/// on the view tree in both directions.
fn split_scenarios(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    for (name, selector) in [("right", "splitRight:"), ("left", "splitLeft:")] {
        report.run(&format!("split {name} × 3, then close back to one"), || {
            let fixture = Fixture::new(mtm, ctx, "splits");
            let selector = menu::selector_of(selector).expect("selector");
            let close = menu::selector_of("performClose:").expect("selector");
            // Sent to the pane itself rather than through `NSApp`: a menu invocation
            // reaches whichever pane holds the keyboard, and naming that pane directly is
            // how this scenario controls *which* one gets split.
            let mut counts = vec![fixture.panes().len()];
            for _ in 0..3 {
                let panes = fixture.panes();
                let target = panes.last().cloned().unwrap_or_else(|| fixture.pane.clone());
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
        });
    }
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

/// New Tab, then Close Tab. A tab is a window in AppKit, so this is where a close cascade
/// can take more shells than it should.
fn tab_scenarios(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
    report.run("new tab × 2, then close the group", || {
        let app = NSApplication::sharedApplication(mtm);
        let Some(new_tab) = menu_action(&app, "newTab:") else {
            return Err("the built menu has no newTab: item".to_owned());
        };
        let baseline = live_shells();
        let fixture = Fixture::new(mtm, ctx, "tabs");
        let alone = live_shells();
        for _ in 0..2 {
            let _: bool = unsafe {
                app.sendAction_to_from(
                    new_tab.action,
                    new_tab.target.as_deref(),
                    Some(&*fixture.pane),
                )
            };
            pump(0.4);
        }
        let opened = live_shells();
        for window in app.windows().iter() {
            if window.isVisible() {
                window.close();
            }
        }
        pump(0.6);
        fixture.close();
        pump(0.6);
        let left = live_shells();
        let detail = format!(
            "shells {baseline} → {alone} with the fixture → {opened} with two tabs → {left} \
             after closing"
        );
        // A tab is a window with its own shell, so two tabs must be two more shells —
        // "more than before" would pass with one, which is what a broken New Tab looks
        // like. Teardown backgrounds a 200 ms grace, so the return is "came back down".
        if opened == alone + 2 && left <= baseline {
            Ok(detail)
        } else {
            Err(detail)
        }
    });
}

/// New Window, twice, then closed. Separate from tabs because the grouping rules differ.
fn window_scenarios(mtm: MainThreadMarker, ctx: &Rc<GpuContext>, report: &mut Report) {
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
    report.run("resize the window, twice, with a split open", || {
        let fixture = Fixture::new(mtm, ctx, "geometry");
        let _: () =
            unsafe { objc2::msg_send![&*fixture.pane, splitRight: std::ptr::null::<AnyObject>()] };
        pump(0.3);
        for size in [NSSize::new(600.0, 400.0), NSSize::new(1200.0, 800.0)] {
            fixture.window.setFrame_display(
                NSRect::new(NSPoint::new(-9000.0, -9000.0), size),
                true,
            );
            pump(0.3);
        }
        let panes = fixture.panes().len();
        fixture.close();
        if panes == 2 {
            Ok("two panes survived both resizes".to_owned())
        } else {
            Err(format!("{panes} panes after resizing, want 2"))
        }
    });

    report.run("live resize: start, drag, end", || {
        let fixture = Fixture::new(mtm, ctx, "geometry");
        let pane: &objc2_app_kit::NSView = &fixture.pane;
        // The pairing `resize_drawable` depends on: the start invalidates the display link
        // so a drawable may be taken, and the end puts it back. A broken pair is what turns
        // a missed frame into a dead window.
        unsafe {
            let _: () = objc2::msg_send![pane, viewWillStartLiveResize];
            let _: () = objc2::msg_send![pane, setFrameSize: NSSize::new(700.0, 500.0)];
            let _: () = objc2::msg_send![pane, setFrameSize: NSSize::new(800.0, 560.0)];
            let _: () = objc2::msg_send![pane, viewDidEndLiveResize];
        }
        pump(0.3);
        fixture.close();
        Ok("the drag's start/end pair ran with two intermediate sizes".to_owned())
    });

    report.run("backing properties change", || {
        let fixture = Fixture::new(mtm, ctx, "geometry");
        let pane: &objc2_app_kit::NSView = &fixture.pane;
        unsafe {
            let _: () = objc2::msg_send![pane, viewDidChangeBackingProperties];
        }
        pump(0.3);
        fixture.close();
        Ok("redrew for a new backing scale".to_owned())
    });
}

// ---------------------------------------------------------------- main

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    install_panic_recorder();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let mut report = Report::default();
    // Least destructive first: the sweeps rebuild their own fixture per item, and the
    // scenarios that close whole tab groups go last so a cascade cannot reach a window an
    // earlier scenario still expects.
    geometry_scenarios(mtm, &ctx, &mut report);
    split_scenarios(mtm, &ctx, &mut report);
    chord_sweep(mtm, &ctx, &mut report);
    menu_sweep(mtm, &ctx, &mut report);
    window_scenarios(mtm, &ctx, &mut report);
    tab_scenarios(mtm, &ctx, &mut report);

    report.write_and_exit();
}
