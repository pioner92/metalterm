//! Cross-subsystem regression coverage for hidden-tab drawable retirement.
//!
//! This fixture needs a real WindowServer/Metal device. Small, nonactivating windows
//! exercise real layer callbacks; this is functional evidence, never a memory benchmark.
//! Pure generation/failure-state tests live beside the retirement state machine.

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("retirement_lifecycle requires the debug-only observation probes");
}

#[cfg(debug_assertions)]
fn main() {
    suite::run();
}

#[cfg(debug_assertions)]
mod suite {
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
    use mt_shell::{TerminalView, window_background as tabs};
    use objc2::rc::Retained;
    use objc2::{Message, msg_send};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSScreen, NSView, NSWindow,
        NSWindowStyleMask, NSWindowTabbingMode, NSWorkspace, NSWorkspaceScreensDidWakeNotification,
    };
    use objc2_foundation::{
        MainThreadMarker, NSDate, NSNotFound, NSPoint, NSRange, NSRect, NSRunLoop, NSSize, NSString,
    };

    fn pump(seconds: f64) {
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    fn wait(label: &str, seconds: f64, mut condition: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs_f64(seconds);
        while !condition() {
            assert!(Instant::now() < until, "timed out: {label}");
            pump(0.01);
        }
        println!("ok {label}");
    }

    fn quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    fn input(pane: &TerminalView, text: &str) {
        let text = NSString::from_str(text);
        let replacement = NSRange::new(NSNotFound as usize, 0);
        unsafe {
            let _: () = msg_send![pane, insertText: &*text, replacementRange: replacement];
        }
    }

    fn make_window(mtm: MainThreadMarker) -> Retained<NSWindow> {
        let size = NSSize::new(640.0, 360.0);
        let visible = NSScreen::mainScreen(mtm).expect("display").visibleFrame();
        let origin = NSPoint::new(
            visible.origin.x + visible.size.width - size.width - 12.0,
            visible.origin.y + 12.0,
        );
        let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
            mtm,
            NSRect::new(origin, size),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::FullSizeContentView,
        ));
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        unsafe { window.setReleasedWhenClosed(false) };
        window
    }

    fn pane(mtm: MainThreadMarker, context: &Rc<GpuContext>) -> Retained<TerminalView> {
        TerminalView::new(
            mtm,
            NSRect::new(NSPoint::ZERO, NSSize::new(640.0, 360.0)),
            Renderer::new(Rc::clone(context), 2.0).expect("renderer"),
        )
    }

    fn collect_panes(root: &NSView, out: &mut Vec<Retained<TerminalView>>) {
        if let Some(pane) = root.downcast_ref::<TerminalView>() {
            out.push(pane.retain());
        } else {
            for child in root.subviews() {
                collect_panes(&child, out);
            }
        }
    }

    fn start(pane: &TerminalView, cwd: &Path) {
        pane.force_active_for_test();
        pane.force_window_key_for_test();
        pane.start_clock_in(Some(cwd));
        pane.start_display_link();
        wait("PTY attached", 10.0, || {
            pane.resize_snapshot().session_grid.is_some()
        });
    }

    fn hidden(pane: &TerminalView) -> bool {
        pane.resize_snapshot().drawable_pixels == [1.0, 1.0]
            && !pane.display_link_resident_for_test()
            && !pane.display_link_resume_armed_for_test()
            && !pane.display_link_verify_armed_for_test()
    }

    fn full(pane: &TerminalView) -> bool {
        let state = pane.resize_snapshot();
        state.drawable_pixels[0] > 1.0
            && state.drawable_pixels[1] > 1.0
            && state.session_grid == Some(state.grid)
            && pane.drawable_layer_attached_for_test()
    }

    struct Cleanup {
        windows: Vec<Retained<NSWindow>>,
        panes: Vec<Retained<TerminalView>>,
        scratch: PathBuf,
    }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            for pane in &self.panes {
                pane.shutdown_session_for_restoration_probe();
            }
            for window in &self.windows {
                window.close();
            }
            pump(0.1);
            let _ = std::fs::remove_dir_all(&self.scratch);
        }
    }

    pub fn run() {
        let args: Vec<_> = std::env::args().collect();
        if args.iter().any(|arg| arg == "--list") {
            if !args.iter().any(|arg| arg == "--ignored") {
                println!("retirement_lifecycle: test");
            }
            return;
        }
        mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
        let mut settings = mt_core::settings::Settings::default();
        settings.set(
            mt_core::Field::WindowConfirmClose,
            &mt_core::Value::Text("never".into()),
        );
        mt_gpu::settings_store::replace_for_tests(settings);
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
        let context = GpuContext::new(DRAWABLE_FORMAT).expect("Metal device");
        let scratch = std::env::temp_dir().join(format!("mt-retirement-{}", std::process::id()));
        std::fs::create_dir(&scratch).expect("unique fixture directory");
        let scratch = std::fs::canonicalize(scratch).expect("canonical fixture directory");
        let window = make_window(mtm);
        let a = pane(mtm, &context);
        let b = pane(mtm, &context);
        let mut cleanup = Cleanup {
            windows: vec![window.clone()],
            panes: vec![a.clone(), b.clone()],
            scratch,
        };
        let guard_before = mt_shell::view::guard_failures();
        tabs::install(&window, &a, mtm);
        window.makeFirstResponder(Some(&a));
        window.orderFrontRegardless();
        start(&a, &cleanup.scratch);
        let identity_a = a.drawable_layer_identity_for_test();
        let cwd_a = a.session_cwd();
        let pid_before = cleanup.scratch.join("pid-before");
        input(
            &a,
            &format!(
                "printf '%s' \"$$\" > {}; printf 'retirement_%s\\n' alive\n",
                quote(&pid_before)
            ),
        );
        wait("original shell executed marker", 5.0, || {
            pid_before.exists() && a.buffer_occurrences_for_test("retirement_alive") > 0
        });
        let original_pid = std::fs::read_to_string(&pid_before).unwrap();
        assert!(!original_pid.is_empty());
        let original_grid = a.resize_snapshot().grid;

        assert!(a.display_link_resident_for_test());
        assert!(tabs::append_tab(&window, &b, mtm, "retirement-b"));
        let armed = a.drawable_retirement_for_test();
        assert!(
            armed.0 && armed.1 == 3,
            "real hide must arm bounded retirement: {armed:?}"
        );
        start(&b, &cleanup.scratch);
        wait(
            "hidden source releases clock and keeps tiny drawable",
            2.0,
            || hidden(&a),
        );
        assert_eq!(
            a.drawable_retirement_for_test().3,
            3,
            "normal display delivered all three replacement buffers"
        );
        assert_eq!(a.drawable_layer_identity_for_test(), identity_a);
        assert_eq!(a.resize_snapshot().grid, original_grid);
        assert_eq!(a.session_cwd(), cwd_a);
        assert_eq!(a.retained_in_flight_frames_for_test(), 0);

        // Switch twice in one main-loop turn. This cancels retirement before any queued
        // callback can run, unlike a test that waits for every hide to settle first.
        for _ in 0..24 {
            assert!(tabs::select_tab(&window, 0));
            assert!(tabs::select_tab(&window, 1));
        }
        assert!(tabs::select_tab(&window, 0));
        wait("rapid return restores full geometry", 2.0, || full(&a));
        wait("rapid return leaves previous source dormant", 2.0, || {
            hidden(&b)
        });
        // Selection resynchronizes the real non-key window policy. The fixture keeps
        // the user's application active, so restore its explicit render witness.
        a.force_active_for_test();
        let frames = a.frame_counts().0;
        let pid_after = cleanup.scratch.join("pid-after");
        input(
            &a,
            &format!(
                "printf '%s' \"$$\" > {}; printf 'retirement_%s\\n' returned\n",
                quote(&pid_after)
            ),
        );
        wait("returned shell still accepts input", 5.0, || {
            pid_after.exists() && a.buffer_occurrences_for_test("retirement_returned") > 0
        });
        wait("returned shell presents output", 5.0, || {
            a.frame_counts().0 > frames
        });
        assert_eq!(std::fs::read_to_string(&pid_after).unwrap(), original_pid);
        assert_eq!(a.drawable_layer_identity_for_test(), identity_a);
        assert!(window.firstResponder().is_some_and(|v| std::ptr::eq(
            &*v as *const _ as *const (),
            &*a as *const _ as *const ()
        )));

        // PTY output must continue entering the model while drawable retirement owns
        // presentation. The marker is not present as a contiguous string in the command.
        input(&a, "sleep 0.15; printf 'retirement_%s\\n' background\n");
        assert!(tabs::select_tab(&window, 1));
        wait("hidden PTY continues to drain output", 5.0, || {
            a.buffer_occurrences_for_test("retirement_background") > 0
        });
        wait(
            "background output does not restart the hidden clock",
            2.0,
            || hidden(&a),
        );

        // The retained view is deliberately resized while hidden. Its PTY must retain
        // the old grid until selection installs a valid current geometry.
        window.setContentSize(NSSize::new(520.0, 300.0));
        window.contentView().unwrap().layoutSubtreeIfNeeded();
        assert_eq!(a.resize_snapshot().drawable_pixels, [1.0, 1.0]);
        assert!(tabs::select_tab(&window, 0));
        wait(
            "resize while dormant restores the current grid",
            2.0,
            || full(&a),
        );
        assert_ne!(a.resize_snapshot().grid, original_grid);
        assert_eq!(a.drawable_layer_identity_for_test(), identity_a);

        // Idle pacing may have paused the original clock before hide. Retirement must
        // briefly unpause that same source, and an explicit deadline must terminate it
        // even if no display callback can be delivered (occlusion/disconnected display).
        wait("selected clock exists before pause", 2.0, || {
            a.display_link_resident_for_test()
        });
        a.set_display_link_paused_for_test(true);
        assert!(tabs::select_tab(&window, 1));
        assert!(a.drawable_retirement_for_test().0);
        assert_eq!(a.display_link_paused_for_test(), Some(false));
        a.expire_drawable_retirement_for_test();
        assert!(hidden(&a));
        assert!(!a.drawable_retirement_for_test().0);
        assert!(tabs::select_tab(&window, 0));
        wait("timeout fallback preserves next activation", 2.0, || {
            full(&a)
        });

        // No native display hardware arrangement is assumed: exercise exactly the
        // identity reconciliation invoked by viewDidMoveToWindow/screen notification.
        assert!(tabs::select_tab(&window, 1));
        a.set_window_display_id_for_test(0xfeed);
        a.reconcile_window_display_for_test();
        wait(
            "display rebind cannot reactivate a hidden pane",
            2.0,
            || hidden(&a),
        );
        unsafe {
            NSWorkspace::sharedWorkspace()
                .notificationCenter()
                .postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
        }
        wait("wake cannot reactivate a hidden pane", 2.0, || hidden(&a));
        assert!(tabs::select_tab(&window, 0));
        wait(
            "pane returns after hidden display reconciliation",
            2.0,
            || full(&a),
        );

        // Transfer immediately after hide, before the old source can finish retirement.
        let destination = make_window(mtm);
        let c = pane(mtm, &context);
        cleanup.windows.push(destination.clone());
        cleanup.panes.push(c.clone());
        tabs::install(&destination, &c, mtm);
        destination.orderFrontRegardless();
        start(&c, &cleanup.scratch);
        assert!(tabs::select_tab(&window, 1));
        assert!(tabs::transfer_tab_id_for_probe(&window, 0, &destination, 1));
        wait(
            "transfer during retirement restores destination geometry",
            2.0,
            || full(&a),
        );
        assert_eq!(a.drawable_layer_identity_for_test(), identity_a);
        assert!(a.buffer_occurrences_for_test("retirement_alive") > 0);
        assert!(a.window().is_some_and(|w| std::ptr::eq(&*w, &*destination)));
        assert_eq!(tabs::tab_count(&window), 1);
        assert_eq!(tabs::tab_count(&destination), 2);

        // Closing a retiring hidden tab must cancel all deferred work. Keep its view
        // retained so stale callbacks would be observable rather than crashing by luck.
        assert!(tabs::select_tab(&destination, 0));
        assert!(tabs::close_tab_for_probe(&destination, 1));
        pump(0.3);
        assert!(!a.display_link_resident_for_test());
        assert!(!a.display_link_resume_armed_for_test());
        assert!(!a.display_link_verify_armed_for_test());
        assert!(a.window().is_none());
        assert_eq!(tabs::tab_count(&destination), 1);
        assert!(!a.drawable_retirement_for_test().0);

        // Window shutdown is independent of individual tab close. Retain the pane to
        // expose any deferred restart that would otherwise be hidden by deallocation.
        let d = pane(mtm, &context);
        cleanup.panes.push(d.clone());
        assert!(tabs::append_tab(&destination, &d, mtm, "close-window"));
        destination.close();
        pump(0.3);
        for closed in [&*c, &*d] {
            assert!(!closed.display_link_resident_for_test());
            assert!(!closed.display_link_resume_armed_for_test());
            assert!(!closed.drawable_retirement_for_test().0);
        }

        // Each split owns its own surface. Retiring a whole tab must drain every pane,
        // and closing one child while hidden must leave its sibling/session alive.
        b.split_for_restoration_probe();
        let mut split = Vec::new();
        collect_panes(&tabs::pane_root(&window).expect("split root"), &mut split);
        assert_eq!(split.len(), 2);
        for part in &split {
            part.force_active_for_test();
            part.force_window_key_for_test();
            cleanup.panes.push(part.clone());
        }
        wait("both split sessions ready", 5.0, || {
            split.iter().all(|p| full(p))
        });
        let split_layers: Vec<_> = split
            .iter()
            .map(|p| p.drawable_layer_identity_for_test())
            .collect();
        let e = pane(mtm, &context);
        cleanup.panes.push(e.clone());
        assert!(tabs::append_tab(&window, &e, mtm, "split-background"));
        start(&e, &cleanup.scratch);
        wait("every hidden split surface retires", 2.0, || {
            split.iter().all(|p| hidden(p))
        });
        assert_eq!(tabs::tab_pane_count_for_probe(&window), 3);
        assert!(tabs::select_tab(&window, 0));
        wait("every split surface restores its current grid", 2.0, || {
            split.iter().all(|p| full(p))
        });
        assert_eq!(
            split
                .iter()
                .map(|p| p.drawable_layer_identity_for_test())
                .collect::<Vec<_>>(),
            split_layers
        );
        assert!(tabs::select_tab(&window, 1));
        tabs::request_surface_close_for_probe(&split[1]);
        wait("hidden child close preserves the sibling tab", 2.0, || {
            tabs::tab_pane_count_for_probe(&window) == 2
        });
        pump(0.3);
        assert!(!split[1].display_link_resident_for_test());
        assert!(!split[1].drawable_retirement_for_test().0);
        assert!(tabs::select_tab(&window, 0));
        wait("split survivor still restores", 2.0, || full(&split[0]));
        assert_eq!(split[0].drawable_layer_identity_for_test(), split_layers[0]);

        // Retirement must not take a second presentation source away from live resize.
        unsafe {
            let _: () = msg_send![&*split[0], viewWillStartLiveResize];
        }
        assert!(tabs::select_tab(&window, 1));
        assert!(!split[0].display_link_resident_for_test());
        assert!(!split[0].drawable_retirement_for_test().0);
        assert!(tabs::select_tab(&window, 0));
        unsafe {
            let _: () = msg_send![&*split[0], viewDidEndLiveResize];
        }
        wait("resize owner can resume after tab return", 2.0, || {
            full(&split[0]) && split[0].display_link_resident_for_test()
        });

        // A user-configured low cap must not stretch three cleanup callbacks into
        // seconds; the selected pane must still return with the configured cap intact.
        let mut slow = mt_core::settings::Settings::default();
        slow.set(
            mt_core::Field::WindowConfirmClose,
            &mt_core::Value::Text("never".into()),
        );
        slow.set(mt_core::Field::FrameCap, &mt_core::Value::Text("1".into()));
        mt_gpu::settings_store::replace_for_tests(slow);
        split[0].adopt_settings_for_test();
        e.adopt_settings_for_test();
        assert!(tabs::select_tab(&window, 1));
        wait(
            "one-Hz setting cannot leave a hidden clock resident",
            2.0,
            || hidden(&split[0]),
        );
        assert!(tabs::select_tab(&window, 0));
        wait(
            "one-Hz setting preserves drawable and PTY geometry",
            2.0,
            || full(&split[0]),
        );

        // Deliberately create visibility debt in the real activation verifier, then
        // hide the pane before the visibility edge. An ordinary occlusion-only test
        // does not exercise this stale-debt branch.
        assert!(tabs::select_tab(&window, 1));
        split[0].expire_drawable_retirement_for_test();
        assert!(tabs::select_tab(&window, 0));
        unsafe {
            let _: () = msg_send![&*split[0], resumeDisplayLinkAfterTabActivation];
        }
        assert!(split[0].display_link_verify_armed_for_test());
        split[0].set_window_visible_for_test(false);
        window.orderOut(None);
        unsafe {
            let _: () = msg_send![&*split[0], verifyDisplayLinkAfterTabActivation];
        }
        assert!(split[0].display_link_verify_waiting_for_visibility_for_test());
        assert!(tabs::select_tab(&window, 1));
        split[0].expire_drawable_retirement_for_test();
        assert!(!split[0].display_link_verify_waiting_for_visibility_for_test());
        let verification_count = split[0].display_link_verifications_for_test();
        pump(0.3);
        assert!(hidden(&split[0]));
        split[0].set_window_visible_for_test(true);
        window.orderFrontRegardless();
        split[0].sync_window_state_for_test();
        pump(0.1);
        assert!(hidden(&split[0]));
        assert_eq!(
            split[0].display_link_verifications_for_test(),
            verification_count
        );
        assert!(tabs::select_tab(&window, 0));
        wait(
            "occluded source returns without stale tiny presentation",
            2.0,
            || full(&split[0]),
        );
        // A many-pane burst is different from repeatedly toggling two sources. Prepare
        // 24 real sessions, then activate and hide all of them in one main-loop turn.
        // Every hide retains exactly its prior source, consumes at most three attempts,
        // and leaves no source behind after callbacks or the existing-pump watchdog.
        let burst_window = make_window(mtm);
        cleanup.windows.push(burst_window.clone());
        let mut burst = Vec::new();
        for index in 0..24 {
            let current = pane(mtm, &context);
            cleanup.panes.push(current.clone());
            if index == 0 {
                tabs::install(&burst_window, &current, mtm);
                burst_window.orderFrontRegardless();
            } else {
                assert!(tabs::append_tab(&burst_window, &current, mtm, "burst"));
            }
            start(&current, &cleanup.scratch);
            burst.push(current);
        }
        wait(
            "initial burst preparation drains hidden sources",
            3.0,
            || burst[..23].iter().all(|p| hidden(p)),
        );
        let before: Vec<_> = burst
            .iter()
            .map(|p| p.drawable_retirement_for_test().3)
            .collect();
        for (index, pane) in burst.iter().enumerate() {
            assert!(tabs::select_tab(&burst_window, index));
            pane.start_display_link();
            assert!(pane.display_link_resident_for_test());
        }
        assert!(tabs::select_tab(&burst_window, 0));
        wait(
            "24-pane burst leaves every hidden pane dormant",
            4.0,
            || burst[1..].iter().all(|p| hidden(p)),
        );
        let mut aggregate = 0;
        for (p, previous) in burst.iter().zip(before) {
            let delta = p.drawable_retirement_for_test().3 - previous;
            assert!(
                delta <= 3,
                "per-pane retirement exceeded its budget: {delta}"
            );
            aggregate += delta;
        }
        assert!(aggregate <= 3 * 24);
        wait("burst selected pane restores current geometry", 2.0, || {
            full(&burst[0])
        });
        input(&burst[0], "printf 'retirement_%s\\n' burst_ok\n");
        wait("burst selected shell still executes input", 5.0, || {
            burst[0].buffer_occurrences_for_test("retirement_burst_ok") > 0
        });
        println!("ok 24-pane aggregate retirement attempts={aggregate}, hidden sources=0");
        assert_eq!(mt_shell::view::guard_failures(), guard_before);
        println!("ok retirement lifecycle preserves shell, model, geometry and ownership");
    }
}
