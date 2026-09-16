//! Regression coverage for custom-tab lifecycle edges found in the branch review.
//!
//! `harness = false` keeps AppKit on the process main thread. Every window stays offscreen
//! under a prohibited activation policy, so the suite cannot take focus. Each scenario is
//! reported on its own line and the run fails at the end, so one regression does not hide
//! the state of the others.

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("tab_regressions requires debug-only lifecycle probes");
}

#[cfg(debug_assertions)]
fn main() {
    suite::run();
}

#[cfg(debug_assertions)]
mod suite {
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use mt_gpu::{DRAWABLE_FORMAT, GpuContext, InitialSessionSpawnGate, Renderer};
    use mt_shell::{TerminalView, window_background as tabs};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, NSObjectProtocol};
    use objc2::{MainThreadOnly, msg_send, sel};
    use objc2_app_kit::{
        NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication,
        NSApplicationActivationPolicy, NSBackingStoreType, NSMenuItem, NSWindow, NSWindowStyleMask,
        NSWindowTabbingMode,
    };
    use objc2_foundation::{
        MainThreadMarker, NSDate, NSNotFound, NSPoint, NSRange, NSRect, NSRunLoop, NSSize, NSString,
    };

    fn pump(seconds: f64) {
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    fn wait_until(seconds: f64, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while !condition() {
            if Instant::now() >= deadline {
                return false;
            }
            pump(0.01);
        }
        true
    }

    fn input(pane: &TerminalView, text: &str) {
        let text = NSString::from_str(text);
        let replacement = NSRange::new(NSNotFound as usize, 0);
        unsafe {
            let _: () = msg_send![pane, insertText: &*text, replacementRange: replacement];
        }
    }

    fn make_window(mtm: MainThreadMarker, ordinal: f64) -> Retained<NSWindow> {
        let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
            mtm,
            NSRect::new(
                NSPoint::new(-9_000.0 + ordinal * 8.0, -9_000.0),
                NSSize::new(640.0, 360.0),
            ),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
        ));
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        unsafe { window.setReleasedWhenClosed(false) };
        window
    }

    fn make_pane(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        window: &NSWindow,
    ) -> Retained<TerminalView> {
        TerminalView::new(
            mtm,
            NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size),
            Renderer::new(Rc::clone(context), window.backingScaleFactor()).expect("renderer"),
        )
    }

    fn install(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        window: &NSWindow,
    ) -> Retained<TerminalView> {
        let pane = make_pane(mtm, context, window);
        tabs::install(window, &pane, mtm);
        window.makeFirstResponder(Some(&pane));
        window.makeKeyAndOrderFront(None);
        pane
    }

    fn append(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        window: &NSWindow,
        title: &str,
    ) -> Retained<TerminalView> {
        let pane = make_pane(mtm, context, window);
        assert!(tabs::append_tab(window, &pane, mtm, title));
        pane
    }

    fn selected_pane(window: &NSWindow) -> Retained<TerminalView> {
        window
            .firstResponder()
            .and_then(|responder| responder.downcast::<TerminalView>().ok())
            .expect("selected TerminalView first responder")
    }

    /// Opens a real Command-T tab whose PTY worker is parked before fork.
    fn open_pending(window: &NSWindow) -> (InitialSessionSpawnGate, Retained<TerminalView>) {
        let gate = InitialSessionSpawnGate::arm();
        assert!(mt_shell::app::open_tab_for_probe(window));
        let pane = selected_pane(window);
        assert!(pane.has_pending_initial_session_for_probe());
        assert!(
            gate.wait_until_blocked(Duration::from_secs(5)),
            "initial-session worker never reached the deterministic gate"
        );
        (gate, pane)
    }

    fn settle(mut gate: InitialSessionSpawnGate) {
        gate.release();
        assert!(gate.wait_until_completed(Duration::from_secs(10)));
        pump(0.2);
    }

    fn cancel_sheet(window: &NSWindow) {
        if let Some(sheet) = window.attachedSheet() {
            window.endSheet_returnCode(&sheet, NSAlertSecondButtonReturn);
            pump(0.2);
        }
    }

    #[derive(Default)]
    struct Report {
        failures: Vec<String>,
    }

    impl Report {
        fn expect(&mut self, name: &str, ok: bool, detail: String) {
            println!("{} {name}: {detail}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                self.failures.push(format!("{name}: {detail}"));
            }
        }
    }

    fn detached_window_owns_one_tab_root(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 0.0);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        let detached = mt_shell::app::detach_tab_for_probe(&window, 1);
        let roots = detached.as_deref().map(tabs::tab_root_view_count_for_probe);
        report.expect(
            "a detached window owns exactly the moved tab's root view",
            roots == Some(1),
            format!("roots={roots:?}"),
        );
        if let Some(detached) = detached {
            detached.close();
        }
        window.close();
        pump(0.05);
    }

    fn fallback_backdrop_stays_below_every_tab(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 1.0);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        let _third = append(mtm, context, &window, "third");
        assert!(tabs::select_tab(&window, 2));
        assert!(tabs::install_backdrop_fallback_for_probe(&window));
        assert!(tabs::select_tab(&window, 0));
        let below = tabs::backdrop_below_every_tab_root_for_probe(&window);
        report.expect(
            "the blur fallback never covers a tab that existed before it",
            below == Some(true),
            format!("below={below:?}"),
        );
        window.close();
        pump(0.05);
    }

    fn refused_transfer_restores_the_source_exactly(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let source = make_window(mtm, 2.0);
        let destination = make_window(mtm, 3.0);
        let _kept = install(mtm, context, &source);
        let moved = append(mtm, context, &source, "moved");
        assert!(tabs::select_tab(&source, 0));
        let _destination_first = install(mtm, context, &destination);
        let links = |window: &NSWindow| {
            (0..tabs::tab_count(window))
                .map(|index| tabs::tab_deep_link_for_probe(window, index))
                .collect::<Vec<_>>()
        };
        let before = links(&source);
        tabs::fail_next_tab_adoption_for_probe();
        let transferred = tabs::transfer_tab_id_for_probe(&source, 1, &destination, 1);
        let after = links(&source);
        let selected = tabs::tab_header_snapshot(&source).selected;
        let moved_owner = moved.window().map(|window| window.windowNumber());
        report.expect(
            "a transfer the destination refuses leaves order, selection and visibility intact",
            !transferred
                && after == before
                && selected == Some(0)
                && tabs::tab_count(&destination) == 1
                && moved_owner == Some(source.windowNumber())
                && moved.isHiddenOrHasHiddenAncestor(),
            format!(
                "transferred={transferred}, before={before:?}, after={after:?}, \
                 selected={selected:?}, destination_tabs={}, moved_owner={moved_owner:?}, \
                 moved_hidden={}",
                tabs::tab_count(&destination),
                moved.isHiddenOrHasHiddenAncestor(),
            ),
        );

        assert!(tabs::set_tab_activity_for_probe(
            &source,
            1,
            77,
            1,
            mt_gpu::TabActivity::Failed,
        ));
        let failure_before = tabs::accessibility_tab_help_for_probe(&source, 1);
        tabs::fail_next_tab_adoption_for_probe();
        let selected_transfer = tabs::transfer_tab_id_for_probe(&source, 0, &destination, 1);
        let failure_after = tabs::accessibility_tab_help_for_probe(&source, 1);
        report.expect(
            "rollback of a selected transfer preserves the temporary neighbour's unread failure",
            !selected_transfer
                && tabs::tab_header_snapshot(&source).selected == Some(0)
                && failure_before == Some("Terminal tab 2 of 2 — Failed".to_owned())
                && failure_after == failure_before,
            format!(
                "transferred={selected_transfer}, selected={:?}, before={failure_before:?}, after={failure_after:?}",
                tabs::tab_header_snapshot(&source).selected,
            ),
        );
        let accepted_transfer = tabs::transfer_tab_id_for_probe(&source, 0, &destination, 1);
        let acknowledged_after_commit = tabs::accessibility_tab_help_for_probe(&source, 0);
        report.expect(
            "a committed selected transfer acknowledges the neighbour selected in its place",
            accepted_transfer
                && tabs::tab_count(&source) == 1
                && tabs::tab_count(&destination) == 2
                && tabs::tab_header_snapshot(&source).selected == Some(0)
                && acknowledged_after_commit == Some("Terminal tab 1 of 1".to_owned()),
            format!(
                "transferred={accepted_transfer}, source_tabs={}, destination_tabs={}, selected={:?}, help={acknowledged_after_commit:?}",
                tabs::tab_count(&source),
                tabs::tab_count(&destination),
                tabs::tab_header_snapshot(&source).selected,
            ),
        );
        source.close();
        destination.close();
        pump(0.05);
    }

    fn context_menu_does_not_switch_tabs(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 4.0);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        assert!(tabs::select_tab(&window, 0));
        let titles = tabs::tab_context_menu_titles_for_probe(&window, 1);
        let selected = tabs::tab_header_snapshot(&window).selected;
        report.expect(
            "a context click on a background tab builds its menu without switching to it",
            titles.iter().any(|title| title == "Close Tab") && selected == Some(0),
            format!("titles={titles:?}, selected={selected:?}"),
        );
        window.close();
        pump(0.05);
    }

    fn disabled_plus_is_not_a_window_drag_handle(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 5.0);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        pump(0.4);
        let sheet = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(200.0, 100.0)),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { sheet.setReleasedWhenClosed(false) };
        window.beginSheet_completionHandler(&sheet, None);
        pump(0.2);
        let admission = tabs::new_tab_admission_for_probe(&window);
        let plus = tabs::tab_header_snapshot(&window).plus_rect_milli;
        let centre = NSPoint::new(
            (plus.0 + plus.2 / 2) as f64 / 1_000.0,
            (plus.1 + plus.3 / 2) as f64 / 1_000.0,
        );
        let hit = tabs::tab_header_hit_for_probe(&window, centre);
        report.expect(
            "a disabled New Tab control stays the control instead of becoming a drag handle",
            admission == Some((false, Some(false))) && hit == Some("plus"),
            format!("admission={admission:?}, plus={plus:?}, hit={hit:?}"),
        );
        window.endSheet(&sheet);
        pump(0.1);
        window.close();
        pump(0.05);
    }

    fn move_tab_to_new_window_command(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 6.0);
        let _first = install(mtm, context, &window);
        let moving = append(mtm, context, &window, "moving");
        let responds = window.respondsToSelector(sel!(moveTabToNewWindow:));
        if responds {
            unsafe {
                let _: () = msg_send![&*window, moveTabToNewWindow: std::ptr::null::<AnyObject>()];
            }
            pump(0.1);
        }
        let owner = moving.window();
        let moved = owner
            .as_deref()
            .is_some_and(|owner| owner.windowNumber() != window.windowNumber())
            && owner
                .as_deref()
                .is_some_and(|owner| tabs::tab_count(owner) == 1)
            && tabs::tab_count(&window) == 1;
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Move Tab to New Window"),
                Some(sel!(moveTabToNewWindow:)),
                &NSString::from_str(""),
            )
        };
        let lone_tab_enabled: Bool = if responds {
            unsafe { msg_send![&*window, validateMenuItem: &*item] }
        } else {
            Bool::YES
        };
        report.expect(
            "Move Tab to New Window carries the live tab out and is disabled for a lone tab",
            responds && moved && !lone_tab_enabled.as_bool(),
            format!(
                "responds={responds}, moved={moved}, lone_tab_enabled={}",
                lone_tab_enabled.as_bool()
            ),
        );
        if let Some(owner) = owner
            && owner.windowNumber() != window.windowNumber()
        {
            owner.close();
        }
        window.close();
        pump(0.05);
    }

    fn red_button_protects_startup_typeahead(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 7.0);
        let _base = install(mtm, context, &window);
        let (gate, pending) = open_pending(&window);
        input(&pending, "echo typed-before-the-first-prompt");
        assert!(tabs::close_tab_for_probe(&window, 0));
        window.performClose(None);
        pump(0.1);
        let sheet = window.attachedSheet().is_some();
        report.expect(
            "the red button protects typeahead that a starting shell has not read",
            sheet && window.isVisible(),
            format!("sheet={sheet}, visible={}", window.isVisible()),
        );
        cancel_sheet(&window);
        settle(gate);
        window.close();
        pump(0.05);
    }

    fn red_button_waits_for_startup_settle(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 8.0);
        let _base = install(mtm, context, &window);
        let (gate, _pending) = open_pending(&window);
        assert!(tabs::close_tab_for_probe(&window, 0));
        window.performClose(None);
        let deferred = window.isVisible() && window.attachedSheet().is_none();
        let closed = wait_until(3.0, || !window.isVisible());
        report.expect(
            "the red button gives a starting shell the same bounded settle as Command-W",
            deferred && closed && window.attachedSheet().is_none(),
            format!("deferred={deferred}, closed_after_settle={closed}"),
        );
        cancel_sheet(&window);
        settle(gate);
        window.close();
        pump(0.05);
    }

    fn close_other_tabs_protects_startup_typeahead(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 9.0);
        let _base = install(mtm, context, &window);
        let (gate, pending) = open_pending(&window);
        input(&pending, "echo typed-before-the-first-prompt");
        assert!(tabs::select_tab(&window, 0));
        tabs::request_other_tabs_close_for_probe(&window);
        pump(0.1);
        let sheet = window.attachedSheet().is_some();
        let kept = tabs::tab_count(&window);
        report.expect(
            "Close Other Tabs protects typeahead in the one tab it would close",
            sheet && kept == 2,
            format!("sheet={sheet}, tabs={kept}"),
        );
        cancel_sheet(&window);
        settle(gate);
        window.close();
        pump(0.05);
    }

    fn buffered_initial_session_is_not_shut_down_on_main(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 10.0);
        let _base = install(mtm, context, &window);
        let (mut gate, _pending) = open_pending(&window);
        // The worker publishes its Session; the adoption callback is queued on the run
        // loop, which this scenario deliberately does not turn before closing the tab.
        gate.release();
        assert!(gate.wait_until_completed(Duration::from_secs(10)));
        let before = mt_core::session::main_thread_shutdowns_for_test();
        assert!(tabs::close_tab_for_probe(&window, 1));
        let after = mt_core::session::main_thread_shutdowns_for_test();
        report.expect(
            "closing a tab whose shell finished spawning never shuts it down on the main thread",
            after == before,
            format!("main-thread shutdowns before={before}, after={after}"),
        );
        pump(0.3);
        window.close();
        pump(0.05);
    }

    fn settings_sync_does_not_force_pane_layout(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 11.0);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        pump(0.3);
        let before = tabs::forced_pane_layouts_for_probe(&window);
        for _ in 0..3 {
            tabs::sync(&window);
        }
        let after_sync = tabs::forced_pane_layouts_for_probe(&window);
        assert!(tabs::select_tab(&window, 0));
        let after_select = tabs::forced_pane_layouts_for_probe(&window);
        report.expect(
            "an unchanged settings broadcast does not force the pane tree through layout",
            after_sync == before && after_select > after_sync,
            format!("before={before}, after_sync={after_sync}, after_select={after_select}"),
        );
        window.close();
        pump(0.05);
    }

    fn close_other_tabs_menu_command(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 12.0);
        let _first = install(mtm, context, &window);
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Close Other Tabs"),
                Some(sel!(performCloseOtherTabs:)),
                &NSString::from_str(""),
            )
        };
        let enabled = |window: &NSWindow| -> bool {
            let valid: Bool = unsafe { msg_send![window, validateMenuItem: &*item] };
            valid.as_bool()
        };
        let lone_tab_enabled = enabled(&window);
        let _second = append(mtm, context, &window, "second");
        let _third = append(mtm, context, &window, "third");
        assert!(tabs::select_tab(&window, 1));
        let many_tabs_enabled = enabled(&window);
        let kept = tabs::tab_deep_link_for_probe(&window, 1);
        unsafe {
            let _: () = msg_send![&*window, performCloseOtherTabs: std::ptr::null::<AnyObject>()];
        }
        pump(0.1);
        // Session-less fixture panes cannot prove they are idle, so the batch may ask
        // first; confirming it is part of the command, not a bypass of it.
        let asked = window.attachedSheet();
        if let Some(sheet) = asked.as_deref() {
            window.endSheet_returnCode(sheet, NSAlertFirstButtonReturn);
        }
        let closed = wait_until(2.0, || tabs::tab_count(&window) == 1);
        let survivor = tabs::tab_deep_link_for_probe(&window, 0);
        report.expect(
            "Window > Close Other Tabs keeps the selected tab and is disabled for a lone tab",
            !lone_tab_enabled && many_tabs_enabled && closed && survivor == kept,
            format!(
                "lone_tab_enabled={lone_tab_enabled}, many_tabs_enabled={many_tabs_enabled}, \
                 asked={}, closed={closed}, kept={kept:?}, survivor={survivor:?}",
                asked.is_some()
            ),
        );
        window.close();
        pump(0.05);
    }

    fn tab_elements_offer_a_voiceover_close_action(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 13.0);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        assert!(tabs::select_tab(&window, 0));
        pump(0.1);
        let actions = tabs::tab_accessibility_actions_for_probe(&window, 1);
        let kept = tabs::tab_deep_link_for_probe(&window, 0);
        let performed = tabs::perform_tab_accessibility_action_for_probe(&window, 1, "Close Tab");
        let closed = wait_until(2.0, || tabs::tab_count(&window) == 1);
        let survivor = tabs::tab_deep_link_for_probe(&window, 0);
        let selected = tabs::tab_header_snapshot(&window).selected;
        // The control that mirrored the closed tab now mirrors New Tab; a stale Close
        // action on it would close whichever tab later reaches that slot.
        let recycled = tabs::tab_accessibility_actions_for_probe(&window, 1);
        report.expect(
            "each tab's accessibility element offers Close Tab, which closes only that tab",
            actions == ["Close Tab"]
                && performed
                && closed
                && survivor == kept
                && selected == Some(0)
                && recycled.is_empty(),
            format!(
                "actions={actions:?}, performed={performed}, closed={closed}, kept={kept:?}, \
                 survivor={survivor:?}, selected={selected:?}, recycled={recycled:?}"
            ),
        );
        window.close();
        pump(0.05);
    }

    fn keyboard_tab_stepping_wraps_and_reaches_the_last_tab(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 14.0);
        let _first = install(mtm, context, &window);
        let _ = tabs::select_tab_relative_for_probe(&window, 1);
        let lone = tabs::tab_header_snapshot(&window).selected;
        let _second = append(mtm, context, &window, "second");
        let third = append(mtm, context, &window, "third");
        let selected = |window: &NSWindow| tabs::tab_header_snapshot(window).selected;
        assert!(tabs::select_tab(&window, 2));
        let _ = tabs::select_tab_relative_for_probe(&window, 1);
        let forward = selected(&window);
        let _ = tabs::select_tab_relative_for_probe(&window, -1);
        let back = selected(&window);
        assert!(tabs::select_tab(&window, 0));
        let _ = tabs::select_last_tab_for_probe(&window);
        let last = selected(&window);
        let focused = std::ptr::eq(&*selected_pane(&window), &*third);
        report.expect(
            "tab stepping wraps both ways, is inert for one tab, and Command-9 focuses the last",
            lone == Some(0) && forward == Some(0) && back == Some(2) && last == Some(2) && focused,
            format!(
                "lone={lone:?}, forward={forward:?}, back={back:?}, last={last:?}, \
                 focused={focused}"
            ),
        );
        window.close();
        pump(0.05);
    }

    fn status_pipeline_reorders_ax_and_expires_without_reentrant_model_borrows(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let reorder = make_window(mtm, 15.0);
        let _first = install(mtm, context, &reorder);
        let _second = append(mtm, context, &reorder, "second");
        assert!(tabs::select_tab(&reorder, 0));
        assert!(tabs::set_tab_activity_for_probe(
            &reorder,
            0,
            101,
            1,
            mt_gpu::TabActivity::Running,
        ));
        assert!(tabs::set_tab_activity_for_probe(
            &reorder,
            1,
            202,
            1,
            mt_gpu::TabActivity::Failed,
        ));
        let before = [
            tabs::accessibility_tab_help_for_probe(&reorder, 0),
            tabs::accessibility_tab_help_for_probe(&reorder, 1),
        ];
        assert!(tabs::reorder_tab_for_probe(&reorder, 0, 2));
        let after = [
            tabs::accessibility_tab_help_for_probe(&reorder, 0),
            tabs::accessibility_tab_help_for_probe(&reorder, 1),
        ];
        report.expect(
            "reorder republishes each stable tab's status to its actual AX slot",
            before
                == [
                    Some("Terminal tab 1 of 2 — Running".to_owned()),
                    Some("Terminal tab 2 of 2 — Failed".to_owned()),
                ]
                && after
                    == [
                        Some("Terminal tab 1 of 2 — Failed".to_owned()),
                        Some("Terminal tab 2 of 2 — Running".to_owned()),
                    ],
            format!("before={before:?}, after={after:?}"),
        );
        reorder.close();
        pump(0.05);

        let expiry = make_window(mtm, 16.0);
        let _first = install(mtm, context, &expiry);
        let _second = append(mtm, context, &expiry, "second");
        assert!(tabs::select_tab(&expiry, 1));
        assert!(tabs::set_tab_activity_for_probe(
            &expiry,
            0,
            303,
            1,
            mt_gpu::TabActivity::Succeeded,
        ));
        assert!(tabs::backdate_tab_activity_for_probe(
            &expiry,
            0,
            303,
            Duration::from_millis(1_300),
        ));
        assert!(tabs::stop_status_timer_for_probe(&expiry));
        let guard_before = mt_shell::view::guard_failures();
        assert!(tabs::set_tab_activity_for_probe(
            &expiry,
            1,
            404,
            1,
            mt_gpu::TabActivity::Running,
        ));
        assert!(tabs::advance_status_animation_for_probe(&expiry));
        let guard_after = mt_shell::view::guard_failures();
        let expired_help = tabs::accessibility_tab_help_for_probe(&expiry, 0);
        assert!(tabs::set_tab_activity_for_probe(
            &expiry,
            0,
            303,
            2,
            mt_gpu::TabActivity::Succeeded,
        ));
        assert!(tabs::sync_status_surface_visibility_for_probe(
            &expiry, true
        ));
        let armed_timer = tabs::status_timer_active_for_probe(&expiry);
        assert!(tabs::sync_status_surface_visibility_for_probe(
            &expiry, false
        ));
        let stopped_timer = tabs::status_timer_active_for_probe(&expiry);
        assert!(tabs::sync_status_surface_visibility_for_probe(
            &expiry, true
        ));
        let rearmed_timer = tabs::status_timer_active_for_probe(&expiry);
        report.expect(
            "expired success cleanup is borrow-safe and the status clock follows visibility",
            guard_after == guard_before
                && expired_help == Some("Terminal tab 1 of 2".to_owned())
                && armed_timer
                && !stopped_timer
                && rearmed_timer,
            format!(
                "guard={guard_before}->{guard_after}, help={expired_help:?}, timers={armed_timer}/{stopped_timer}/{rearmed_timer}"
            ),
        );
        expiry.close();
        pump(0.05);

        let close_select = make_window(mtm, 17.0);
        let _first = install(mtm, context, &close_select);
        let _second = append(mtm, context, &close_select, "second");
        let _third = append(mtm, context, &close_select, "third");
        assert!(tabs::select_tab(&close_select, 0));
        assert!(tabs::set_tab_activity_for_probe(
            &close_select,
            1,
            505,
            1,
            mt_gpu::TabActivity::Failed,
        ));
        assert!(tabs::set_tab_activity_for_probe(
            &close_select,
            2,
            606,
            1,
            mt_gpu::TabActivity::Failed,
        ));
        assert!(tabs::close_tab_for_probe(&close_select, 0));
        let selected_help = tabs::accessibility_tab_help_for_probe(&close_select, 0);
        let background_help = tabs::accessibility_tab_help_for_probe(&close_select, 1);
        report.expect(
            "closing the selected tab acknowledges only the neighbour selected in its place",
            selected_help == Some("Terminal tab 1 of 2".to_owned())
                && background_help == Some("Terminal tab 2 of 2 — Failed".to_owned()),
            format!("selected={selected_help:?}, background={background_help:?}"),
        );
        close_select.close();
        pump(0.05);
    }

    fn real_protocol_status_pipeline_preserves_completion_identity(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 18.0);
        let first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        assert!(tabs::select_tab(&window, 1));

        assert!(first.install_session_output_for_restoration_probe(b"\x1b]133;C\x07work"));
        first.pump_session_once_for_restoration_probe();
        let running = tabs::accessibility_tab_help_for_probe(&window, 0);

        assert!(first.enqueue_session_output_for_restoration_probe(b"\x1b]133;D;7\x07"));
        first.pump_session_once_for_restoration_probe();
        let failed = tabs::accessibility_tab_help_for_probe(&window, 0);

        assert!(tabs::select_tab(&window, 0));
        let acknowledged = tabs::accessibility_tab_help_for_probe(&window, 0);
        assert!(first.enqueue_session_output_for_restoration_probe(b"\x1b]9;4;1;50\x07"));
        first.pump_session_once_for_restoration_probe();
        let progress = tabs::accessibility_tab_help_for_probe(&window, 0);
        assert!(first.enqueue_session_output_for_restoration_probe(b"\x1b]9;4;2\x07"));
        first.pump_session_once_for_restoration_probe();
        let unknown_error = tabs::accessibility_tab_help_for_probe(&window, 0);
        assert!(first.enqueue_session_output_for_restoration_probe(b"\x1b]9;4;4\x07"));
        first.pump_session_once_for_restoration_probe();
        let unknown_pause = tabs::accessibility_tab_help_for_probe(&window, 0);
        assert!(first.enqueue_session_output_for_restoration_probe(b"\x1b]9;4;0\x07"));
        first.pump_session_once_for_restoration_probe();
        let after_remove = tabs::accessibility_tab_help_for_probe(&window, 0);

        assert!(tabs::select_tab(&window, 1));
        assert!(
            first.enqueue_session_output_for_restoration_probe(b"\x1b]133;C\x07\x1b]9;4;1;60\x07")
        );
        first.pump_session_once_for_restoration_probe();
        assert!(first.enqueue_session_output_for_restoration_probe(b"\x1b]133;D;7\x07"));
        first.pump_session_once_for_restoration_probe();
        let masked = tabs::accessibility_tab_help_for_probe(&window, 0);
        assert!(first.enqueue_session_output_for_restoration_probe(b"\x1b]9;4;0\x07"));
        first.pump_session_once_for_restoration_probe();
        let first_reveal = tabs::accessibility_tab_help_for_probe(&window, 0);

        report.expect(
            "real PTY bytes reach renderer tracking, controller dismissal, progress, and AX",
            running == Some("Terminal tab 1 of 2 — Running".to_owned())
                && failed == Some("Terminal tab 1 of 2 — Failed".to_owned())
                && acknowledged == Some("Terminal tab 1 of 2".to_owned())
                && progress == Some("Terminal tab 1 of 2 — Progress 50%".to_owned())
                && unknown_error == Some("Terminal tab 1 of 2 — Progress error".to_owned())
                && unknown_pause == Some("Terminal tab 1 of 2 — Progress paused".to_owned())
                && after_remove == Some("Terminal tab 1 of 2".to_owned())
                && masked == Some("Terminal tab 1 of 2 — Progress 60%".to_owned())
                && first_reveal == Some("Terminal tab 1 of 2 — Failed".to_owned()),
            format!(
                "running={running:?}, failed={failed:?}, acknowledged={acknowledged:?}, \
                 progress={progress:?}, error={unknown_error:?}, pause={unknown_pause:?}, \
                 after_remove={after_remove:?}, masked={masked:?}, first_reveal={first_reveal:?}"
            ),
        );
        first.shutdown_session_for_restoration_probe();
        window.close();
        pump(0.05);
    }

    pub fn run() {
        let args: Vec<_> = std::env::args().collect();
        if args.iter().any(|arg| arg == "--list") {
            if !args.iter().any(|arg| arg == "--ignored") {
                println!("tab_regressions: test");
            }
            return;
        }

        mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
        // The default Confirm close policy (`running`) is the one these scenarios pin.
        mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::default());
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let context = GpuContext::new(DRAWABLE_FORMAT).expect("Metal device");
        let guard_before = mt_shell::view::guard_failures();
        let mut report = Report::default();

        detached_window_owns_one_tab_root(mtm, &context, &mut report);
        fallback_backdrop_stays_below_every_tab(mtm, &context, &mut report);
        refused_transfer_restores_the_source_exactly(mtm, &context, &mut report);
        context_menu_does_not_switch_tabs(mtm, &context, &mut report);
        disabled_plus_is_not_a_window_drag_handle(mtm, &context, &mut report);
        move_tab_to_new_window_command(mtm, &context, &mut report);
        red_button_protects_startup_typeahead(mtm, &context, &mut report);
        red_button_waits_for_startup_settle(mtm, &context, &mut report);
        close_other_tabs_protects_startup_typeahead(mtm, &context, &mut report);
        buffered_initial_session_is_not_shut_down_on_main(mtm, &context, &mut report);
        settings_sync_does_not_force_pane_layout(mtm, &context, &mut report);
        close_other_tabs_menu_command(mtm, &context, &mut report);
        tab_elements_offer_a_voiceover_close_action(mtm, &context, &mut report);
        keyboard_tab_stepping_wraps_and_reaches_the_last_tab(mtm, &context, &mut report);
        status_pipeline_reorders_ax_and_expires_without_reentrant_model_borrows(
            mtm,
            &context,
            &mut report,
        );
        real_protocol_status_pipeline_preserves_completion_identity(mtm, &context, &mut report);

        let guard_after = mt_shell::view::guard_failures();
        report.expect(
            "no AppKit callback panicked",
            guard_after == guard_before,
            format!("guard failures before={guard_before}, after={guard_after}"),
        );
        assert!(
            report.failures.is_empty(),
            "{} tab regression(s):\n{}",
            report.failures.len(),
            report.failures.join("\n")
        );
    }
}
