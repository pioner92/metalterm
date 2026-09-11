//! What a tab is called, end to end, in a real tab group.
//!
//! Two claims, neither of which a unit test can reach:
//!
//!   1. **A tab wears the folder its shell is in.** `window_title`'s folder tier is unit
//!      tested, but nothing there proves the string ever arrives: it has to come out of a
//!      real zsh's OSC 7, through the session, through the 20 Hz model pump, onto an
//!      `NSWindow`. Every link in that is AppKit or a pty.
//!   2. **`Rename Tab…` is on the tab's context menu, and a rename sticks.** The menu
//!      belongs to a private `NSTabBar` and only exists once a group does, so a test that
//!      does not build a window cannot see it at all. The pin is the harder half: the model
//!      pump keeps setting the *window's* title 20 times a second, and the whole design
//!      rests on that not touching the tab's own label.
//!
//! `harness = false` for the reason `pane_lifecycle` gives: AppKit is main-thread only and
//! libtest runs each `#[test]` on a spawned thread. Windows are parked far off screen under
//! `Prohibited` activation policy, so nothing appears and nothing is typed anywhere.

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSWindow, NSWindowButton, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
    NSWorkspace, NSWorkspaceScreensDidWakeNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSNotFound, NSNotificationCenter, NSObjectProtocol, NSPoint, NSRange,
    NSRect, NSRunLoop, NSSize, NSString,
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

/// Pumps until `done` or `limit` seconds have gone by. The shell has to start, load the
/// integration and print a prompt before OSC 7 exists at all; a fixed sleep either flakes or
/// wastes seconds on every run.
fn pump_until(limit: f64, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(limit);
    while std::time::Instant::now() < deadline {
        if done() {
            return;
        }
        pump(0.05);
    }
}

/// A directory with a name no other thing on the machine has, so a tab reading it proves the
/// string came from *this* shell.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mt-tab-title-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// A window shaped like `app::make_window`'s — the tabbing identifier and style mask are
/// what decide whether a group forms at all.
fn make_window(mtm: MainThreadMarker, title: &str) -> Retained<NSWindow> {
    let size = NSSize::new(900.0, 600.0);
    // The shipped class, not a bare `NSWindow`: the menu item's action is delivered to the
    // window, so a plain one would leave the item grey — which is the bug this now guards.
    let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
        mtm,
        NSRect::new(NSPoint::new(-9000.0, -9000.0), size),
        NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView,
    ));
    window.setTitle(&NSString::from_str(title));
    window.setTabbingMode(NSWindowTabbingMode::Preferred);
    window.setTabbingIdentifier(&NSString::from_str("metalterm-terminal"));
    unsafe { window.setReleasedWhenClosed(false) };
    window
}

fn install_pane(
    mtm: MainThreadMarker,
    ctx: &std::rc::Rc<GpuContext>,
    window: &NSWindow,
    cwd: &Path,
) -> Retained<TerminalView> {
    let renderer = Renderer::new(std::rc::Rc::clone(ctx), 2.0).expect("no renderer");
    let size = window.contentLayoutRect().size;
    let view = TerminalView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), size), renderer);
    mt_shell::window_background::install(window, &view, mtm);
    window.makeFirstResponder(Some(&view));
    window.makeKeyAndOrderFront(None);
    view.start_clock_in(Some(cwd));
    view.start_display_link();
    view
}

/// A key event delivered only to this process. `performKeyEquivalent:` is the shipped
/// route for `⌘1`…`⌘9`; nothing is posted to the window server.
fn send_command_digit(window: &NSWindow, digit: &str, key_code: u16) -> bool {
    let text = NSString::from_str(digit);
    let Some(event) =
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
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
        )
    else {
        return false;
    };
    window.performKeyEquivalent(&event)
}

fn is_selected(group_window: &NSWindow, expected: &NSWindow) -> bool {
    group_window
        .tabGroup()
        .and_then(|group| group.selectedWindow())
        .is_some_and(|selected| std::ptr::eq(&*selected, expected))
}

fn post_window_state_changed(window: &NSWindow) {
    unsafe {
        NSNotificationCenter::defaultCenter().postNotificationName_object(
            &NSString::from_str("NSWindowDidChangeOcclusionStateNotification"),
            Some(window.as_ref()),
        );
    }
}

/// Sends committed text only to this test process's terminal input client.
fn insert_text(pane: &TerminalView, text: &str) {
    let text = NSString::from_str(text);
    unsafe {
        let _: () = msg_send![
            pane,
            insertText: &*text,
            replacementRange: NSRange::new(NSNotFound as usize, 0)
        ];
    }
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
            println!("tab_title: test");
        }
        return;
    }
    mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
    // This suite exercises native tab routing without putting an interactive sheet in an
    // offscreen test. The close-policy behaviour itself is covered by the unit and PTY tests.
    let mut settings = mt_core::settings::Settings::default();
    settings.set(
        mt_core::Field::WindowConfirmClose,
        &mt_core::Value::Text(String::from("never")),
    );
    mt_gpu::settings_store::replace_for_tests(settings);
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");

    let dir_one = scratch("one");
    let dir_two = scratch("two");
    let name_one = dir_one.file_name().unwrap().to_string_lossy().into_owned();
    let name_two = dir_two.file_name().unwrap().to_string_lossy().into_owned();

    let one = make_window(mtm, "tab-one");
    let pane_one = install_pane(mtm, &ctx, &one, &dir_one);

    let two = make_window(mtm, "tab-two");
    one.addTabbedWindow_ordered(&two, NSWindowOrderingMode::Above);
    let pane_two = install_pane(mtm, &ctx, &two, &dir_two);
    pump(0.5);

    let mut problems: Vec<String> = Vec::new();
    let mut expect = |what: &str, ok: bool, detail: String| {
        println!("{} {what}: {detail}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            problems.push(format!("{what}: {detail}"));
        }
    };

    // R9f-11: the arithmetic and claim were unit-tested, but no test had ever put two
    // windows in a group, pressed the chord and read AppKit's selected window.
    one.makeKeyAndOrderFront(None);
    pump(0.2);
    expect(
        "the first tab is selected before the chord",
        is_selected(&one, &one),
        format!("selectedWindow is first: {}", is_selected(&one, &one)),
    );
    expect(
        "the first tab keeps its traffic lights above the Metal content",
        traffic_lights_frontmost(&one),
        format!("titlebar frontmost={}", traffic_lights_frontmost(&one)),
    );
    let first_selected = pane_one.resize_snapshot();
    let second_hidden = pane_two.resize_snapshot();
    let initial_link_pause = (
        pane_one.display_link_paused_for_test(),
        pane_two.display_link_paused_for_test(),
    );
    expect(
        "only the selected tab keeps a running full-size Metal drawable",
        first_selected.drawable_pixels[0] > 1.0
            && first_selected.drawable_pixels[1] > 1.0
            && second_hidden.drawable_pixels == [1.0, 1.0]
            && initial_link_pause == (Some(false), Some(true)),
        format!(
            "selected {:?}, hidden {:?}, paused {:?}",
            first_selected.drawable_pixels, second_hidden.drawable_pixels, initial_link_pause
        ),
    );

    // Hidden native tabs keep their PTY/model pump but deliberately release their large
    // drawable and pause their presentation clock. Wake recovery must replace both clocks
    // without starting, allocating or presenting a full-size surface for the hidden member.
    pane_one.force_active_for_test();
    pane_two.force_active_for_test();
    let first_before_wake = pane_one.resize_snapshot();
    let second_before_wake = pane_two.resize_snapshot();
    let first_lifecycle_before = pane_one.display_link_lifecycle_for_test();
    let second_lifecycle_before = pane_two.display_link_lifecycle_for_test();
    let workspace = NSWorkspace::sharedWorkspace();
    unsafe {
        workspace
            .notificationCenter()
            .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
    }
    pump(0.2);
    let first_after_wake = pane_one.resize_snapshot();
    let second_after_wake = pane_two.resize_snapshot();
    let first_lifecycle_after = pane_one.display_link_lifecycle_for_test();
    let second_lifecycle_after = pane_two.display_link_lifecycle_for_test();
    let pause_after_wake = (
        pane_one.display_link_paused_for_test(),
        pane_two.display_link_paused_for_test(),
    );
    let rebound_once = |before: (Option<usize>, u64, u64, u64),
                        after: (Option<usize>, u64, u64, u64)| {
        before.0.is_some()
            && after.0.is_some()
            && exactly_one_delivery(before.1, after.1)
            && exactly_one_delivery(before.3, after.3)
    };
    expect(
        "display wake preserves hidden-tab drawable residency",
        rebound_once(first_lifecycle_before, first_lifecycle_after)
            && rebound_once(second_lifecycle_before, second_lifecycle_after)
            && first_after_wake.display_ticks > first_before_wake.display_ticks
            && second_after_wake.display_ticks == second_before_wake.display_ticks
            && first_after_wake.submitted_frames > first_before_wake.submitted_frames
            && second_after_wake.submitted_frames == second_before_wake.submitted_frames
            && first_after_wake.drawable_pixels == first_before_wake.drawable_pixels
            && second_after_wake.drawable_pixels == [1.0, 1.0]
            && pause_after_wake == (Some(false), Some(true)),
        format!(
            "selected {:?}/{:?} frames {}->{}, hidden {:?}/{:?} frames {}->{}, \
             ticks {}->{}, drawables {:?}/{:?}, paused {:?}",
            first_lifecycle_before,
            first_lifecycle_after,
            first_before_wake.submitted_frames,
            first_after_wake.submitted_frames,
            second_lifecycle_before,
            second_lifecycle_after,
            second_before_wake.submitted_frames,
            second_after_wake.submitted_frames,
            second_before_wake.display_ticks,
            second_after_wake.display_ticks,
            first_after_wake.drawable_pixels,
            second_after_wake.drawable_pixels,
            pause_after_wake
        ),
    );
    let claimed = send_command_digit(&one, "2", 19);
    // Offscreen windows under Prohibited activation do not receive WindowServer
    // occlusion transitions. Deliver the same notification production receives when a
    // native tab changes so this fixture exercises the registered selector too.
    post_window_state_changed(&one);
    post_window_state_changed(&two);
    pump(0.2);
    expect(
        "⌘2 selects the second tab",
        claimed && is_selected(&one, &two),
        format!(
            "claimed={claimed}, second selected={}",
            is_selected(&one, &two)
        ),
    );
    expect(
        "the selected second tab keeps its traffic lights above the Metal content",
        traffic_lights_frontmost(&two),
        format!("titlebar frontmost={}", traffic_lights_frontmost(&two)),
    );
    let first_hidden = pane_one.resize_snapshot();
    let second_selected = pane_two.resize_snapshot();
    let pause_after_switch = (
        pane_one.display_link_paused_for_test(),
        pane_two.display_link_paused_for_test(),
    );
    expect(
        "switching tabs transfers drawable residency and the one running clock",
        first_hidden.drawable_pixels == [1.0, 1.0]
            && second_selected.drawable_pixels == first_selected.drawable_pixels
            && first_hidden.session_grid == first_selected.session_grid
            && second_selected.session_grid == second_hidden.session_grid
            && pause_after_switch == (Some(true), Some(false)),
        format!(
            "first drawable {:?}, second drawable {:?}, grids {:?}/{:?}, paused {:?}",
            first_hidden.drawable_pixels,
            second_selected.drawable_pixels,
            first_hidden.session_grid,
            second_selected.session_grid,
            pause_after_switch
        ),
    );
    let first_hidden_ticks = first_hidden.display_ticks;
    let second_selected_ticks = second_selected.display_ticks;
    pump(0.2);
    let first_still_hidden = pane_one.resize_snapshot();
    let second_still_selected = pane_two.resize_snapshot();
    expect(
        "a hidden tab emits no display ticks while the selected tab keeps rendering",
        first_still_hidden.display_ticks == first_hidden_ticks
            && second_still_selected.display_ticks > second_selected_ticks,
        format!(
            "hidden ticks {}->{}, selected ticks {}->{}",
            first_hidden_ticks,
            first_still_hidden.display_ticks,
            second_selected_ticks,
            second_still_selected.display_ticks
        ),
    );
    const HIDDEN_MODEL_MARKER: &str = "hidden-model-still-pumps";
    insert_text(
        &pane_one,
        "printf '\\033[2J\\033[Hhidden-model-still-pumps'\r",
    );
    pump_until(3.0, || {
        pane_one.buffer_occurrences_for_test(HIDDEN_MODEL_MARKER) > 0
    });
    let first_after_hidden_output = pane_one.resize_snapshot();
    expect(
        "a paused hidden tab still consumes PTY output without presentation ticks",
        pane_one.buffer_occurrences_for_test(HIDDEN_MODEL_MARKER) > 0
            && first_after_hidden_output.display_ticks == first_still_hidden.display_ticks
            && pane_one.display_link_paused_for_test() == Some(true),
        format!(
            "marker={}, ticks {}->{}, paused {:?}",
            pane_one.buffer_occurrences_for_test(HIDDEN_MODEL_MARKER),
            first_still_hidden.display_ticks,
            first_after_hidden_output.display_ticks,
            pane_one.display_link_paused_for_test()
        ),
    );
    let switched_back = send_command_digit(&two, "1", 18);
    post_window_state_changed(&one);
    post_window_state_changed(&two);
    pump(0.2);
    let first_restored = pane_one.resize_snapshot();
    let pause_after_restore = (
        pane_one.display_link_paused_for_test(),
        pane_two.display_link_paused_for_test(),
    );
    expect(
        "a suspended tab restores its exact drawable and display clock when selected again",
        switched_back
            && is_selected(&two, &one)
            && first_restored.drawable_pixels == first_selected.drawable_pixels
            && first_restored.display_ticks > first_after_hidden_output.display_ticks
            && pause_after_restore == (Some(false), Some(true)),
        format!(
            "claimed={switched_back}, first selected={}, drawable {:?}, ticks {}->{}, paused {:?}",
            is_selected(&two, &one),
            first_restored.drawable_pixels,
            first_after_hidden_output.display_ticks,
            first_restored.display_ticks,
            pause_after_restore
        ),
    );

    // The website-only flicker was a native-tab ownership race: both retained windows
    // keep their 20 Hz model pump, and the hidden one's `sync_mouse_moved_events` used to
    // clear the selected window's process-wide hover. Put a real URL at a deterministic
    // grid cell, then enter the same post-guard renderer/registry core as both production
    // pointer paths. The activation guard has its own exhaustive truth-table test because
    // Prohibited offscreen fixtures intentionally cannot become key windows.
    const HOVER_URL: &str = "https://example.dev/x";
    insert_text(
        &pane_one,
        "printf '\\033[2J\\033[Hsee https://example.dev/x'\r",
    );
    pump_until(3.0, || pane_one.buffer_occurrences_for_test(HOVER_URL) > 0);
    let first_hover = pane_one.native_tab_link_hover_probe_for_test(&pane_two, (6, 0));
    expect(
        "a real link hover survives the hidden native tab's model pump and still clears",
        first_hover == [true, true, true],
        format!("acquired/survived/cleared={first_hover:?}"),
    );

    let switched_to_second = send_command_digit(&one, "2", 19);
    post_window_state_changed(&one);
    post_window_state_changed(&two);
    insert_text(
        &pane_two,
        "printf '\\033[2J\\033[Hsee https://example.dev/x'\r",
    );
    pump_until(3.0, || pane_two.buffer_occurrences_for_test(HOVER_URL) > 0);
    let second_hover = pane_two.native_tab_link_hover_probe_for_test(&pane_one, (6, 0));
    expect(
        "the same hover invariants hold after native-tab selection changes",
        switched_to_second && is_selected(&one, &two) && second_hover == [true, true, true],
        format!(
            "switched={switched_to_second}, selected={}, acquired/survived/cleared={second_hover:?}",
            is_selected(&one, &two),
        ),
    );

    let _ = send_command_digit(&one, "2", 19);
    post_window_state_changed(&one);
    post_window_state_changed(&two);
    pump(0.2);

    // 1. The folder reaches the tab. Both windows, because only the *key* pane writes a
    //    title and a tab that lost focus keeps the last one it set.
    pump_until(10.0, || {
        one.title().to_string() == name_one && two.title().to_string() == name_two
    });
    expect(
        "the tab a shell started in wears that folder's name",
        one.title().to_string() == name_one,
        format!("{:?} (want {name_one:?})", one.title().to_string()),
    );
    expect(
        "so does the second tab, with its own folder",
        two.title().to_string() == name_two,
        format!("{:?} (want {name_two:?})", two.title().to_string()),
    );

    // 2. The item is on the menu AppKit owns.
    let titles = mt_shell::tabmenu::context_menu_titles(&two);
    expect(
        "Rename Tab… is on the tab's context menu",
        titles.iter().any(|title| title == "Rename Tab…"),
        format!("{titles:?}"),
    );
    // Installed on every focus change, so the guard against a second copy is not academic.
    expect(
        "installing it again adds nothing",
        titles.iter().filter(|t| *t == "Rename Tab…").count() == 1,
        format!(
            "{} copies in {titles:?}",
            titles.iter().filter(|t| *t == "Rename Tab…").count()
        ),
    );
    expect(
        "AppKit's own items are still there, and still first",
        titles.first().map(String::as_str) == Some("Close Tab"),
        format!("{titles:?}"),
    );

    expect(
        "the menu validates its items, which is what decides enabled vs grey",
        mt_shell::tabmenu::context_menu_validates(&two),
        "autoenablesItems".to_string(),
    );

    expect(
        "the item is enabled, not grey — the window must answer renameTab:",
        mt_shell::tabmenu::rename_item_state(&two) == Some((true, true, true)),
        format!(
            "(has target, answers renameTab:, enabled) = {:?}",
            mt_shell::tabmenu::rename_item_state(&two)
        ),
    );

    // 3. The pin holds against the pump. `sync_window_title` is still setting the window's
    //    title 20 times a second underneath this.
    two.tab().setTitle(Some(&NSString::from_str("Some task")));
    pump(0.6);
    expect(
        "a renamed tab keeps its name while the pump runs",
        two.tab().title().to_string() == "Some task",
        format!("{:?} (want \"Some task\")", two.tab().title().to_string()),
    );
    expect(
        "and the window underneath still tracks the folder",
        two.title().to_string() == name_two,
        format!("{:?} (want {name_two:?})", two.title().to_string()),
    );

    // 4. Clearing it gives the tab back to the folder — the empty-name path, through the
    //    same call the dialog's OK button makes. Whitespace counts as empty.
    mt_shell::tabmenu::apply_rename(&two, "  Renamed again  ");
    expect(
        "a name is trimmed before it lands on the tab",
        two.tab().title().to_string() == "Renamed again",
        format!("{:?}", two.tab().title().to_string()),
    );
    mt_shell::tabmenu::apply_rename(&two, "   ");
    pump(0.3);
    expect(
        "clearing the name hands the tab back to the folder",
        two.tab().title().to_string() == name_two,
        format!("{:?} (want {name_two:?})", two.tab().title().to_string()),
    );

    // 5. A second, independent group gets the item too. The menu belongs to the group, not
    //    to the app — two groups, two `NSMenu`s (measured by `tab_menu_probe`) — so a cache
    //    that merely remembered "this window is done" would leave the second group without
    //    an item, and `Move Tab to New Window` on AppKit's own menu is how a user gets there.
    let three = make_window(mtm, "tab-three");
    // `open_window`'s trick: shown in `Preferred` mode with the same tabbing identifier,
    // AppKit folds a new window straight into the existing group instead of starting one.
    three.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let pane_three = install_pane(mtm, &ctx, &three, &dir_one);
    three.setTabbingMode(NSWindowTabbingMode::Preferred);
    pump(0.4);
    let four = make_window(mtm, "tab-four");
    three.addTabbedWindow_ordered(&four, NSWindowOrderingMode::Above);
    let pane_four = install_pane(mtm, &ctx, &four, &dir_two);
    pump(1.0);

    let second_group = mt_shell::tabmenu::context_menu_titles(&four);
    expect(
        "a second, independent group is really a second group",
        four.tabGroup().map(|g| g.windows().len()) == Some(2),
        format!("{:?} windows", four.tabGroup().map(|g| g.windows().len())),
    );
    expect(
        "the second group's own menu carries the item as well",
        second_group.iter().filter(|t| *t == "Rename Tab…").count() == 1,
        format!("{second_group:?}"),
    );
    if let Some(group) = four.tabGroup() {
        group.setSelectedWindow(Some(&three));
        post_window_state_changed(&three);
        post_window_state_changed(&four);
        pump(0.2);
    }
    expect(
        "the unselected member of the second group also suspends its drawable and clock",
        pane_three.resize_snapshot().drawable_pixels[0] > 1.0
            && pane_four.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && pane_three.display_link_paused_for_test() == Some(false)
            && pane_four.display_link_paused_for_test() == Some(true),
        format!(
            "selected {:?}, hidden {:?}, paused {:?}/{:?}",
            pane_three.resize_snapshot().drawable_pixels,
            pane_four.resize_snapshot().drawable_pixels,
            pane_three.display_link_paused_for_test(),
            pane_four.display_link_paused_for_test()
        ),
    );

    // 6. Two windows that have *each* already been installed for, pulled out of their groups
    //    and tabbed together, form a group whose menu is new and has no item on it. This is
    //    the case that says the install must be remembered per *bar*, not per window: a cache
    //    that only knew "this window is done" would skip both and leave the new group without
    //    a rename. `Move Tab to New Window` on AppKit's own menu is how a user gets here.
    if let (Some(group_one), Some(group_two)) = (two.tabGroup(), four.tabGroup()) {
        group_one.removeWindow(&two);
        group_two.removeWindow(&four);
        post_window_state_changed(&four);
        pump(0.5);
        expect(
            "moving a hidden tab to its own window restores its drawable and clock",
            pane_four.resize_snapshot().drawable_pixels == first_selected.drawable_pixels
                && pane_four.display_link_paused_for_test() == Some(false),
            format!(
                "detached {:?}, paused {:?}",
                pane_four.resize_snapshot().drawable_pixels,
                pane_four.display_link_paused_for_test()
            ),
        );
        two.addTabbedWindow_ordered(&four, NSWindowOrderingMode::Above);
        four.makeKeyAndOrderFront(None);
        post_window_state_changed(&two);
        post_window_state_changed(&four);
        pump(1.0);
    }
    let regrouped = mt_shell::tabmenu::context_menu_titles(&four);
    expect(
        "regrouping two installed tabs selects one clock and pauses the other",
        four.tabGroup().map(|g| g.windows().len()) == Some(2)
            && pane_four.display_link_paused_for_test() == Some(false)
            && pane_two.display_link_paused_for_test() == Some(true),
        format!(
            "{:?} windows, paused hidden {:?}, selected {:?}",
            four.tabGroup().map(|g| g.windows().len()),
            pane_two.display_link_paused_for_test(),
            pane_four.display_link_paused_for_test()
        ),
    );
    expect(
        "and that new group's menu gets the item too",
        regrouped.iter().filter(|t| *t == "Rename Tab…").count() == 1,
        format!("{regrouped:?}"),
    );

    // AppKit owns this item and retargets it to the right-clicked tab's NSWindow. The
    // shipped subclass must answer it directly so all other tabs are one atomic close,
    // not a series of delegate callbacks that can be interrupted by one confirmation.
    expect(
        "the terminal window answers AppKit's Close Other Tabs action",
        four.respondsToSelector(sel!(performCloseOtherTabs:)),
        "respondsToSelector: performCloseOtherTabs:".to_string(),
    );
    if let Some(group) = four.tabGroup() {
        group.setSelectedWindow(Some(&four));
    }
    let _: () = unsafe {
        msg_send![
            &*four,
            performCloseOtherTabs: std::ptr::null::<AnyObject>()
        ]
    };
    pump(0.5);
    expect(
        "Close Other Tabs preserves its target and closes the rest",
        four.isVisible() && !two.isVisible(),
        format!(
            "target visible {}, other visible {}",
            four.isVisible(),
            two.isVisible()
        ),
    );

    // Closing a native tabbed window makes AppKit ask every member window through its
    // delegate. Reproduce those callbacks in one run-loop turn: neither tab may disappear
    // early, and the delayed coordinator must eventually close the complete group.
    let five = make_window(mtm, "tab-five");
    five.setTabbingMode(NSWindowTabbingMode::Disallowed);
    let _pane_five = install_pane(mtm, &ctx, &five, &dir_one);
    five.setTabbingMode(NSWindowTabbingMode::Preferred);
    let six = make_window(mtm, "tab-six");
    five.addTabbedWindow_ordered(&six, NSWindowOrderingMode::Above);
    let _pane_six = install_pane(mtm, &ctx, &six, &dir_two);
    pump(0.3);
    five.performClose(None);
    six.performClose(None);
    expect(
        "a grouped window close waits before destroying any tab",
        five.isVisible() && six.isVisible(),
        format!(
            "first visible {}, second visible {}",
            five.isVisible(),
            six.isVisible()
        ),
    );
    pump(0.5);
    expect(
        "the native close batch destroys the whole tab group atomically",
        !five.isVisible() && !six.isVisible(),
        format!(
            "first visible {}, second visible {}",
            five.isVisible(),
            six.isVisible()
        ),
    );

    expect(
        "none of it raised anything at the ObjC boundary",
        guard_failures() == 0,
        format!("{} guard failures (want 0)", guard_failures()),
    );

    let _ = std::fs::remove_dir_all(&dir_one);
    let _ = std::fs::remove_dir_all(&dir_two);

    if problems.is_empty() {
        println!("\ntab title: the folder arrives, the item installs, the rename holds");
    } else {
        eprintln!("\ntab title: {} failed", problems.len());
        for problem in &problems {
            eprintln!("  - {problem}");
        }
        std::process::exit(1);
    }
}
