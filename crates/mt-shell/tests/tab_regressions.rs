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
        NSApplicationActivationPolicy, NSBackingStoreType, NSEvent, NSEventModifierFlags,
        NSEventType, NSMenuItem, NSView, NSWindow, NSWindowStyleMask, NSWindowTabbingMode,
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

    fn header_mouse(window: &NSWindow, kind: NSEventType, point: NSPoint) -> Retained<NSEvent> {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, point, NSEventModifierFlags::empty(), 0.0, window.windowNumber(), None, 1, 1, 1.0,
        ).expect("header mouse event")
    }

    // This offscreen suite pins the receiving view's AppKit admission contract and the
    // resulting responder actions separately. Direct responder dispatch cannot prove
    // WindowServer activation; that requires a physical click in a visible inactive app.
    fn admitted_header_down(window: &NSWindow, point: NSPoint) -> Retained<NSView> {
        let header = tabs::tab_header_view_for_probe(window).expect("header");
        let event = header_mouse(window, NSEventType::LeftMouseDown, point);
        let parent = unsafe { header.superview() }.expect("header parent");
        let parent_point = parent.convertPoint_fromView(point, None);
        let receiver: *mut NSView = unsafe { msg_send![&*header, hitTest: parent_point] };
        assert_eq!(receiver.cast_const(), &*header as *const NSView);
        let accepts: bool = unsafe { msg_send![&*header, acceptsFirstMouse: &*event] };
        assert!(
            accepts,
            "the physical hit receiver must admit the activation click"
        );
        unsafe {
            let _: () = msg_send![&*header, mouseDown: &*event];
        }
        header
    }

    fn admitted_header_press(window: &NSWindow, point: NSPoint) {
        let header = admitted_header_down(window, point);
        let up = header_mouse(window, NSEventType::LeftMouseUp, point);
        unsafe {
            let _: () = msg_send![&*header, mouseUp: &*up];
        }
    }

    fn close_point(window: &NSWindow, index: usize) -> NSPoint {
        let header = tabs::tab_header_view_for_probe(window).expect("header");
        let (rects, _, _, _) = tabs::tab_presentation_geometry_for_probe(window);
        let (x, y, width, height) = rects[index];
        // The centre of the trailing close affordance at this suite's default UI zoom.
        header.convertPoint_toView(
            NSPoint::new(
                (x + width - 14_000) as f64 / 1_000.0,
                (y + height / 2) as f64 / 1_000.0,
            ),
            None,
        )
    }

    fn hover_header(window: &NSWindow, point: NSPoint) {
        let header = tabs::tab_header_view_for_probe(window).expect("header");
        let moved = header_mouse(window, NSEventType::MouseMoved, point);
        unsafe {
            let _: () = msg_send![&*header, mouseMoved: &*moved];
        }
    }

    fn inactive_header_first_mouse_is_pure_and_scoped(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 23.0);
        let first = install(mtm, context, &window);
        let second = append(mtm, context, &window, "second");
        assert!(tabs::set_reduce_motion_for_probe(&window, true));
        assert!(tabs::select_tab(&window, 0));
        window.resignKeyWindow();
        assert!(!window.isKeyWindow());
        let header = tabs::tab_header_view_for_probe(&window).expect("header");
        let before = tabs::tab_header_snapshot(&window);
        let clock = tabs::interaction_clock_metrics_for_probe(&window);
        let body = tabs::tab_drag_point_for_probe(&window, 1).expect("body");
        let close = close_point(&window, 1);
        let nil_accepts: bool =
            unsafe { msg_send![&*header, acceptsFirstMouse: Option::<&NSEvent>::None] };
        for point in [body, close] {
            let event = header_mouse(&window, NSEventType::LeftMouseDown, point);
            for _ in 0..8 {
                let accepts: bool = unsafe { msg_send![&*header, acceptsFirstMouse: &*event] };
                assert!(accepts);
            }
        }
        let content_accepts: bool =
            unsafe { msg_send![&*first, acceptsFirstMouse: Option::<&NSEvent>::None] };
        let after = tabs::tab_header_snapshot(&window);
        report.expect(
            "first-mouse admission is header-only and does not activate, select, close, draw or arm a clock",
            nil_accepts && !content_accepts && !window.isKeyWindow()
                && std::ptr::eq(&*selected_pane(&window), &*first)
                && before.selected == after.selected && before.labels == after.labels
                && before.draw_calls == after.draw_calls
                && clock == tabs::interaction_clock_metrics_for_probe(&window)
                && tabs::tab_drag_snapshot_for_probe(&window).is_none(),
            format!("nil={nil_accepts}, content={content_accepts}, selected={:?}, draws={}->{}", after.selected, before.draw_calls, after.draw_calls),
        );
        admitted_header_press(&window, body);
        report.expect(
            "one admitted tab click selects that tab, restores terminal focus and releases drag state",
            tabs::tab_header_snapshot(&window).selected == Some(1)
                && tabs::tab_count(&window) == 2
                && std::ptr::eq(&*selected_pane(&window), &*second)
                && tabs::tab_drag_snapshot_for_probe(&window).is_none(),
            format!("selected={:?}, count={}", tabs::tab_header_snapshot(&window).selected, tabs::tab_count(&window)),
        );
        assert!(tabs::select_tab(&window, 0));
        window.resignKeyWindow();
        assert!(!window.isKeyWindow());
        let target = tabs::tab_drag_point_for_probe(&window, 0).expect("drag target");
        let header = admitted_header_down(&window, body);
        let selected_on_down = tabs::tab_header_snapshot(&window).selected == Some(1)
            && std::ptr::eq(&*selected_pane(&window), &*second);
        let dragged = header_mouse(&window, NSEventType::LeftMouseDragged, target);
        let up = header_mouse(&window, NSEventType::LeftMouseUp, target);
        unsafe {
            let _: () = msg_send![&*header, mouseDragged: &*dragged];
        }
        let active = tabs::tab_drag_snapshot_for_probe(&window) == Some((1, 0, true));
        unsafe {
            let _: () = msg_send![&*header, mouseUp: &*up];
        }
        report.expect(
            "the admitted first mouse-down preserves the normal drag/reorder and focus contract",
            selected_on_down
                && active
                && tabs::tab_header_snapshot(&window).labels[0] == "second"
                && tabs::tab_header_snapshot(&window).selected == Some(0)
                && tabs::tab_count(&window) == 2
                && std::ptr::eq(&*selected_pane(&window), &*second)
                && tabs::tab_drag_snapshot_for_probe(&window).is_none(),
            format!(
                "active={active}, selected={:?}",
                tabs::tab_header_snapshot(&window).selected
            ),
        );
        window.close();
    }

    fn inactive_header_close_targets_and_confirmation(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 24.0);
        let first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        let third = append(mtm, context, &window, "third");
        assert!(tabs::set_reduce_motion_for_probe(&window, true));
        assert!(tabs::select_tab(&window, 0));
        let kept = tabs::tab_deep_link_for_probe(&window, 0);
        let surviving = tabs::tab_deep_link_for_probe(&window, 2);
        window.resignKeyWindow();
        let point = close_point(&window, 1);
        hover_header(&window, point);
        admitted_header_press(&window, point);
        report.expect(
            "one admitted close click removes only the hovered background tab and preserves focus",
            tabs::tab_count(&window) == 2
                && tabs::tab_deep_link_for_probe(&window, 0) == kept
                && tabs::tab_deep_link_for_probe(&window, 1) == surviving
                && std::ptr::eq(&*selected_pane(&window), &*first)
                && tabs::tab_drag_snapshot_for_probe(&window).is_none(),
            format!(
                "count={}, selected={:?}",
                tabs::tab_count(&window),
                tabs::tab_header_snapshot(&window).selected
            ),
        );
        assert!(tabs::finish_pointer_close_series_for_probe(&window));
        window.resignKeyWindow();
        let point = close_point(&window, 0);
        hover_header(&window, point);
        admitted_header_press(&window, point);
        report.expect(
            "closing the selected tab with one admitted click focuses the surviving terminal",
            tabs::tab_count(&window) == 1
                && tabs::tab_deep_link_for_probe(&window, 0) == surviving
                && std::ptr::eq(&*selected_pane(&window), &*third)
                && tabs::tab_drag_snapshot_for_probe(&window).is_none(),
            format!(
                "count={}, selected={:?}",
                tabs::tab_count(&window),
                tabs::tab_header_snapshot(&window).selected
            ),
        );
        window.close();

        // Renderers cache the close policy, so establish Always before creating the
        // confirmation fixture rather than relying on an unrelated settings refresh.
        let settings = mt_gpu::settings_store::shared();
        settings.borrow_mut().set(
            mt_core::Field::WindowConfirmClose,
            &mt_core::Value::Text("always".into()),
        );
        let window = make_window(mtm, 25.0);
        let first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        assert!(tabs::set_reduce_motion_for_probe(&window, true));
        assert!(tabs::select_tab(&window, 0));
        let kept = tabs::tab_deep_link_for_probe(&window, 0);
        let target = tabs::tab_deep_link_for_probe(&window, 1);
        window.resignKeyWindow();
        let point = close_point(&window, 1);
        hover_header(&window, point);
        admitted_header_press(&window, point);
        let prompted = window.attachedSheet().is_some() && tabs::tab_count(&window) == 2;
        cancel_sheet(&window);
        report.expect(
            "an admitted close still asks for confirmation and Cancel preserves both tabs and focus",
            prompted && tabs::tab_count(&window) == 2
                && tabs::tab_deep_link_for_probe(&window, 0) == kept
                && tabs::tab_deep_link_for_probe(&window, 1) == target
                && std::ptr::eq(&*selected_pane(&window), &*first)
                && window.attachedSheet().is_none(),
            format!("prompted={prompted}, count={}", tabs::tab_count(&window)),
        );
        window.close();
        settings.borrow_mut().set(
            mt_core::Field::WindowConfirmClose,
            &mt_core::Value::Text("running".into()),
        );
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

    /// `⌘⇧]`/`⌘⇧[` as a US layout delivers them (`}`/`{`), through the pane's real
    /// `performKeyEquivalent:`. Only `ascii_shortcut_layout` is live, so on a non-Latin
    /// input source this exercises the physical-key path instead.
    fn command_shift_bracket_events_step_tabs(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        use mt_shell::keys::vk;
        let window = make_window(mtm, 16.0);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "second");
        assert!(tabs::select_tab(&window, 0));
        let press = |chars: &str, key_code: u16| -> bool {
            let text = NSString::from_str(chars);
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown,
                NSPoint::ZERO,
                NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
                0.0,
                window.windowNumber(),
                None,
                &text,
                &text,
                false,
                key_code,
            )
            .expect("key event");
            selected_pane(&window).performKeyEquivalent(&event)
        };
        let selected = |window: &NSWindow| tabs::tab_header_snapshot(window).selected;
        let claimed_next = press("}", vk::BRACKET_RIGHT);
        let next = selected(&window);
        let claimed_previous = press("{", vk::BRACKET_LEFT);
        let previous = selected(&window);
        report.expect(
            "Command-Shift-brackets reported as braces switch tabs",
            claimed_next && next == Some(1) && claimed_previous && previous == Some(0),
            format!(
                "claimed_next={claimed_next}, next={next:?}, \
                 claimed_previous={claimed_previous}, previous={previous:?}"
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
            "expired success cleanup is borrow-safe and status work follows visibility",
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

    fn status_compositor_layers_and_wake_lifecycle(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 18.0);
        window.setFrameOrigin(NSPoint::new(24.0, 24.0));
        window.setAlphaValue(0.001);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "observer");
        assert!(tabs::select_tab(&window, 1));
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));

        let before = tabs::status_clock_metrics_for_probe(&window).expect("status metrics");
        let backing_before =
            tabs::status_layer_backing_for_probe(&window).expect("idle backing state");
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            505,
            1,
            mt_gpu::TabActivity::Progress(mt_core::ProgressReport {
                state: mt_core::ProgressState::Indeterminate,
                progress: None,
            }),
        ));
        let armed = tabs::status_clock_metrics_for_probe(&window).expect("armed compositor");
        let backing_armed =
            tabs::status_layer_backing_for_probe(&window).expect("animated backing state");
        pump(0.05);
        let initial_motion = tabs::status_layer_motion_for_probe(&window, 0)
            .expect("indeterminate presentation layer");
        let draws_before_motion = tabs::tab_header_snapshot(&window).draw_calls;
        let compositor_motion_arrived = wait_until(0.5, || {
            tabs::status_layer_motion_for_probe(&window, 0)
                .is_some_and(|motion| (motion - initial_motion).abs() > 0.25)
        });
        let draws_after_motion = tabs::tab_header_snapshot(&window).draw_calls;
        for _ in 0..3 {
            assert!(tabs::sync_status_surface_visibility_for_probe(
                &window, true
            ));
        }
        let deduplicated = tabs::status_clock_metrics_for_probe(&window).expect("live compositor");

        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            505,
            2,
            mt_gpu::TabActivity::Idle,
        ));
        let stopped = tabs::status_clock_metrics_for_probe(&window).expect("stopped clock");
        let backing_stopped =
            tabs::status_layer_backing_for_probe(&window).expect("retained backing state");
        pump(0.1);
        let after_stop = tabs::status_clock_metrics_for_probe(&window).expect("quiet clock");

        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            505,
            3,
            mt_gpu::TabActivity::Succeeded,
        ));
        let held_success = tabs::status_clock_metrics_for_probe(&window).expect("success hold");
        pump(0.35);
        let held_later = tabs::status_clock_metrics_for_probe(&window).expect("success held");
        let fade_started = wait_until(0.7, || {
            tabs::status_clock_metrics_for_probe(&window).is_some_and(|metrics| metrics.0)
        });
        pump(0.04);
        let fading_success =
            tabs::status_clock_metrics_for_probe(&window).expect("success compositor fade");
        let success_motion =
            tabs::status_layer_motion_for_probe(&window, 0).expect("success presentation layer");
        let draws_before_success_motion = tabs::tab_header_snapshot(&window).draw_calls;
        pump(0.08);
        let success_motion_later = tabs::status_layer_motion_for_probe(&window, 0)
            .expect("moving success presentation layer");
        let draws_after_success_motion = tabs::tab_header_snapshot(&window).draw_calls;
        let success_expired = wait_until(0.7, || {
            tabs::accessibility_tab_help_for_probe(&window, 0)
                == Some("Terminal tab 1 of 2".to_owned())
        });
        let after_success = tabs::status_clock_metrics_for_probe(&window).expect("expired success");

        assert!(tabs::set_reduce_motion_for_probe(&window, true));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            505,
            4,
            mt_gpu::TabActivity::Succeeded,
        ));
        let reduced_success = tabs::status_clock_metrics_for_probe(&window).expect("reduced hold");
        let reduced_expired = wait_until(1.5, || {
            tabs::accessibility_tab_help_for_probe(&window, 0)
                == Some("Terminal tab 1 of 2".to_owned())
        });
        let after_reduced = tabs::status_clock_metrics_for_probe(&window).expect("reduced expiry");

        assert!(tabs::set_reduce_motion_for_probe(&window, false));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            505,
            5,
            mt_gpu::TabActivity::Running,
        ));
        let resumed = tabs::status_clock_metrics_for_probe(&window).expect("resumed compositor");
        pump(0.05);
        let resumed_motion =
            tabs::status_layer_motion_for_probe(&window, 0).expect("running presentation layer");
        let draws_before_running_motion = tabs::tab_header_snapshot(&window).draw_calls;
        let running_motion_arrived = wait_until(0.5, || {
            tabs::status_layer_motion_for_probe(&window, 0)
                .is_some_and(|motion| (motion - resumed_motion).abs() > 0.01)
        });
        let draws_after_running_motion = tabs::tab_header_snapshot(&window).draw_calls;
        assert!(tabs::sync_status_surface_visibility_for_probe(
            &window, false
        ));
        let hidden = tabs::status_clock_metrics_for_probe(&window).expect("hidden clock");
        pump(0.1);
        let hidden_later = tabs::status_clock_metrics_for_probe(&window).expect("quiet hidden");
        assert!(tabs::sync_status_surface_visibility_for_probe(
            &window, true
        ));
        let shown = tabs::status_clock_metrics_for_probe(&window).expect("shown compositor");
        pump(0.05);
        let shown_motion = tabs::status_layer_motion_for_probe(&window, 0)
            .expect("shown running presentation layer");
        let shown_motion_arrived = wait_until(0.5, || {
            tabs::status_layer_motion_for_probe(&window, 0)
                .is_some_and(|motion| (motion - shown_motion).abs() > 0.01)
        });

        window.close();
        let closed = tabs::status_clock_metrics_for_probe(&window).expect("closed clock");
        pump(0.1);
        let closed_later = tabs::status_clock_metrics_for_probe(&window).expect("quiet close");
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));

        report.expect(
            "Core Animation drives status motion without main-thread redraw and stops across every lifecycle edge",
            !before.0
                && !before.1
                && backing_before == (false, false)
                && armed.0
                && backing_armed == (true, true)
                && armed.2 == before.2 + 1
                && armed.3 == 1
                && compositor_motion_arrived
                && draws_after_motion == draws_before_motion
                && deduplicated.2 == armed.2
                && deduplicated.3 == armed.3
                && !stopped.0
                && !stopped.1
                && backing_stopped == (true, true)
                && after_stop.3 == stopped.3
                && !held_success.0
                && held_success.1
                && held_later.3 == held_success.3
                && fade_started
                && fading_success.0
                && fading_success.3 == 1
                && success_motion_later + 0.02 < success_motion
                && draws_after_success_motion == draws_before_success_motion
                && success_expired
                && !after_success.0
                && !after_success.1
                && !reduced_success.0
                && reduced_success.1
                && reduced_expired
                && after_reduced.3 == reduced_success.3
                && !after_reduced.0
                && !after_reduced.1
                && resumed.0
                && !resumed.1
                && resumed.3 == 3
                && running_motion_arrived
                && draws_after_running_motion == draws_before_running_motion
                && !hidden.0
                && !hidden.1
                && hidden_later.2 == hidden.2
                && shown.0
                && shown.2 == resumed.2 + 1
                && shown.3 == 3
                && shown_motion_arrived
                && !closed.0
                && !closed.1
                && closed_later.3 == closed.3,
            format!(
                "before={before:?}/{backing_before:?}, armed={armed:?}/{backing_armed:?}, compositor_motion={compositor_motion_arrived}, progress_draws={draws_before_motion}->{draws_after_motion}, dedup={deduplicated:?}, \
                 stopped={stopped:?}/{backing_stopped:?}->{after_stop:?}, held={held_success:?}->{held_later:?}, \
                 fade={fade_started}/{fading_success:?}, success_motion={success_motion:.3}->{success_motion_later:.3}, success_draws={draws_before_success_motion}->{draws_after_success_motion}, expired={success_expired}/{after_success:?}, \
                 reduced={reduced_success:?}/{reduced_expired}/{after_reduced:?}, \
                 resumed={resumed:?}/{running_motion_arrived}, running_draws={draws_before_running_motion}->{draws_after_running_motion}, hidden={hidden:?}->{hidden_later:?}, \
                 shown={shown:?}/{shown_motion_arrived}, closed={closed:?}->{closed_later:?}"
            ),
        );
    }

    fn masked_success_keeps_its_original_fade_and_expiry_deadline(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        report: &mut Report,
    ) {
        let window = make_window(mtm, 19.0);
        window.setFrameOrigin(NSPoint::new(24.0, 24.0));
        window.setAlphaValue(0.001);
        let _first = install(mtm, context, &window);
        let _second = append(mtm, context, &window, "observer");
        assert!(tabs::select_tab(&window, 1));
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window,
            Some(true),
        ));

        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            710,
            1,
            mt_gpu::TabActivity::Succeeded,
        ));
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            711,
            1,
            mt_gpu::TabActivity::Running,
        ));
        pump(0.5);
        assert!(tabs::set_tab_activity_for_probe(
            &window,
            0,
            711,
            2,
            mt_gpu::TabActivity::Idle,
        ));

        let revealed_help = tabs::accessibility_tab_help_for_probe(&window, 0);
        let revealed = tabs::status_clock_metrics_for_probe(&window).expect("revealed success");
        let fade_started = wait_until(0.7, || {
            tabs::status_clock_metrics_for_probe(&window)
                .is_some_and(|metrics| metrics.0 && metrics.3 > revealed.3)
        });
        let expired = wait_until(0.8, || {
            tabs::accessibility_tab_help_for_probe(&window, 0)
                == Some("Terminal tab 1 of 2".to_owned())
        });
        let finished = tabs::status_clock_metrics_for_probe(&window).expect("expired success");

        report.expect(
            "an unmasked success fades and expires on its original completion deadline",
            revealed_help == Some("Terminal tab 1 of 2 — Completed".to_owned())
                && !revealed.0
                && revealed.1
                && fade_started
                && expired
                && !finished.0
                && !finished.1,
            format!(
                "help={revealed_help:?}, revealed={revealed:?}, fade={fade_started}, expired={expired}, finished={finished:?}"
            ),
        );
        assert!(tabs::set_status_surface_visibility_override_for_probe(
            &window, None,
        ));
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

        inactive_header_first_mouse_is_pure_and_scoped(mtm, &context, &mut report);
        inactive_header_close_targets_and_confirmation(mtm, &context, &mut report);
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
        command_shift_bracket_events_step_tabs(mtm, &context, &mut report);
        status_pipeline_reorders_ax_and_expires_without_reentrant_model_borrows(
            mtm,
            &context,
            &mut report,
        );
        real_protocol_status_pipeline_preserves_completion_identity(mtm, &context, &mut report);
        masked_success_keeps_its_original_fade_and_expiry_deadline(mtm, &context, &mut report);
        status_compositor_layers_and_wake_lifecycle(mtm, &context, &mut report);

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
