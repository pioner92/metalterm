//! Deterministic AppKit coverage for a tab whose initial PTY worker is still pending.
//!
//! The debug-only gate stops the target worker immediately before CWD resolution/fork.
//! That makes hide, transfer and close happen inside the real pending interval without
//! relying on machine load or sleeps.

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("pending_tab_lifecycle requires debug-only lifecycle probes");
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

    use mt_gpu::{DRAWABLE_FORMAT, GpuContext, InitialSessionSpawnGate, Renderer};
    use mt_shell::{TerminalView, window_background as tabs};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSWindow, NSWindowStyleMask,
        NSWindowTabbingMode,
    };
    use objc2_foundation::{
        MainThreadMarker, NSDate, NSNotFound, NSPoint, NSRange, NSRect, NSRunLoop, NSSize, NSString,
    };

    fn pump(seconds: f64) {
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    fn wait(label: &str, seconds: f64, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out: {label}");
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

    fn make_window(mtm: MainThreadMarker, ordinal: f64) -> Retained<NSWindow> {
        let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
            mtm,
            NSRect::new(
                NSPoint::new(-9_000.0 + ordinal * 8.0, -9_000.0),
                NSSize::new(400.0, 240.0),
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

    fn install_base(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        window: &NSWindow,
        cwd: &Path,
    ) -> Retained<TerminalView> {
        let pane = make_pane(mtm, context, window);
        tabs::install(window, &pane, mtm);
        window.makeFirstResponder(Some(&pane));
        window.makeKeyAndOrderFront(None);
        pane.force_active_for_test();
        pane.force_window_key_for_test();
        pane.start_clock_in(Some(cwd));
        pane.start_display_link();
        wait("base PTY attached", 10.0, || {
            pane.resize_snapshot().session_grid.is_some()
        });
        input(&pane, "printf '\\033]7;file://localhost%s\\007' \"$PWD\"\n");
        wait("base CWD published", 5.0, || {
            pane.session_cwd().as_deref() == cwd.to_str()
        });
        pane
    }

    fn selected_pane(window: &NSWindow) -> Retained<TerminalView> {
        window
            .firstResponder()
            .and_then(|responder| responder.downcast::<TerminalView>().ok())
            .expect("selected TerminalView first responder")
    }

    fn open_pending(window: &NSWindow) -> (InitialSessionSpawnGate, Retained<TerminalView>, u64) {
        let gate = InitialSessionSpawnGate::arm();
        let callbacks = TerminalView::initial_session_adoption_callbacks_for_probe();
        assert!(mt_shell::app::open_tab_for_probe(window));
        let pane = selected_pane(window);
        assert!(pane.has_pending_initial_session_for_probe());
        assert!(
            gate.wait_until_blocked(Duration::from_secs(5)),
            "target initial-session worker never reached the deterministic gate"
        );
        (gate, pane, callbacks)
    }

    fn finish_pending_worker(
        gate: &mut InitialSessionSpawnGate,
        callback_before: u64,
        pane: &TerminalView,
    ) {
        gate.release();
        assert!(
            gate.wait_until_completed(Duration::from_secs(10)),
            "initial-session worker did not publish its result"
        );
        wait("completion callback delivered exactly once", 5.0, || {
            TerminalView::initial_session_adoption_callbacks_for_probe() == callback_before + 1
        });
        wait("pending registry entry consumed", 5.0, || {
            !pane.has_pending_initial_session_for_probe()
        });
    }

    fn expected_once(cwd: &Path) -> String {
        format!("{}|once\n", cwd.to_string_lossy())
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
                println!("pending_tab_lifecycle: test");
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
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let context = GpuContext::new(DRAWABLE_FORMAT).expect("Metal device");
        let scratch =
            std::env::temp_dir().join(format!("mt-pending-tab-lifecycle-{}", std::process::id()));
        std::fs::create_dir(&scratch).expect("unique fixture directory");
        let scratch = std::fs::canonicalize(scratch).expect("canonical fixture directory");
        let source_cwd = scratch.join("source-cwd");
        let destination_cwd = scratch.join("destination-cwd");
        std::fs::create_dir(&source_cwd).expect("source CWD");
        std::fs::create_dir(&destination_cwd).expect("destination CWD");

        let source = make_window(mtm, 0.0);
        let destination = make_window(mtm, 1.0);
        let source_base = install_base(mtm, &context, &source, &source_cwd);
        let destination_base = install_base(mtm, &context, &destination, &destination_cwd);
        let guard_before = mt_shell::view::guard_failures();
        let mut cleanup = Cleanup {
            windows: vec![source.clone(), destination.clone()],
            panes: vec![source_base.clone(), destination_base.clone()],
            scratch,
        };

        // Hide the new tab while its worker is stopped before fork. Typeahead belongs to
        // the retained renderer and must reach the eventual PTY once, even while its
        // presentation source is retired.
        destination.makeKeyAndOrderFront(None);
        source.makeKeyAndOrderFront(None);
        let (mut hide_gate, hidden_pending, hide_callbacks) = open_pending(&source);
        cleanup.panes.push(hidden_pending.clone());
        let hide_output = source_cwd.join("hidden-pending.txt");
        input(
            &hidden_pending,
            &format!("printf '%s|once\\n' \"$PWD\" >> {}\n", quote(&hide_output)),
        );
        assert!(tabs::select_tab(&source, 0));
        assert!(hidden_pending.has_pending_initial_session_for_probe());
        assert!(hidden_pending.isHiddenOrHasHiddenAncestor());
        let retirement_before_timeout = hidden_pending.drawable_retirement_for_test();
        assert!(retirement_before_timeout.0);
        hidden_pending.set_display_link_paused_for_test(true);
        source.orderOut(None);
        wait("pending hidden source obeys its watchdog", 2.0, || {
            !hidden_pending.display_link_resident_for_test()
        });
        let retirement_after_timeout = hidden_pending.drawable_retirement_for_test();
        assert!(!retirement_after_timeout.0);
        assert_eq!(
            retirement_after_timeout.3, retirement_before_timeout.3,
            "the paused link cannot satisfy retirement; only the model-pump deadline may stop it"
        );
        let stopped_pumps = hidden_pending.pending_retirement_pump_callbacks_for_probe();
        pump(0.15);
        assert_eq!(
            hidden_pending.pending_retirement_pump_callbacks_for_probe(),
            stopped_pumps,
            "the pending-session watchdog must stop after retirement expires"
        );

        // The same still-pending tab can return and hide again. Its ordinary model pump
        // remains stopped, so the real hide transition must arm a fresh bounded watchdog.
        source.makeKeyAndOrderFront(None);
        assert!(tabs::select_tab(&source, 1));
        wait(
            "pending return recreates its selected display source",
            2.0,
            || hidden_pending.display_link_resident_for_test(),
        );
        let pumps_before_rehide = hidden_pending.pending_retirement_pump_callbacks_for_probe();
        assert!(tabs::select_tab(&source, 0));
        let rearmed = hidden_pending.drawable_retirement_for_test();
        assert!(rearmed.0);
        hidden_pending.set_display_link_paused_for_test(true);
        source.orderOut(None);
        wait("pending re-hide rearms its watchdog", 2.0, || {
            !hidden_pending.display_link_resident_for_test()
        });
        assert!(
            hidden_pending.pending_retirement_pump_callbacks_for_probe() > pumps_before_rehide,
            "the second hide needs a new bounded pending-session watchdog"
        );
        finish_pending_worker(&mut hide_gate, hide_callbacks, &hidden_pending);
        wait("hidden pending typeahead executed", 5.0, || {
            std::fs::read_to_string(&hide_output)
                .is_ok_and(|contents| contents == expected_once(&source_cwd))
        });
        assert_eq!(hidden_pending.session_cwd().as_deref(), source_cwd.to_str());
        assert_eq!(tabs::tab_header_snapshot(&source).selected, Some(0));
        source.makeKeyAndOrderFront(None);
        assert!(tabs::select_tab(&source, 1));
        assert!(std::ptr::eq(&*selected_pane(&source), &*hidden_pending));
        assert!(tabs::close_tab_for_probe(&source, 1));

        // Move the exact retained TabRecord while its worker is gated. Completion looks
        // the view up by stable owner, so it must attach in the destination and retain
        // the source CWD, stable TabId/deep link and one buffered command.
        source.makeKeyAndOrderFront(None);
        let (mut transfer_gate, transferred, transfer_callbacks) = open_pending(&source);
        cleanup.panes.push(transferred.clone());
        let transferred_id = tabs::tab_deep_link_for_probe(&source, 1).expect("pending tab ID");
        let transfer_output = source_cwd.join("transferred-pending.txt");
        input(
            &transferred,
            &format!(
                "printf '%s|once\\n' \"$PWD\" >> {}\n",
                quote(&transfer_output)
            ),
        );
        assert!(tabs::transfer_tab_id_for_probe(&source, 1, &destination, 1));
        assert_eq!(tabs::tab_count(&source), 1);
        assert_eq!(tabs::tab_count(&destination), 2);
        assert_eq!(
            tabs::tab_deep_link_for_probe(&destination, 1).as_deref(),
            Some(transferred_id.as_str())
        );
        assert!(
            transferred
                .window()
                .is_some_and(|window| { window.windowNumber() == destination.windowNumber() })
        );
        finish_pending_worker(&mut transfer_gate, transfer_callbacks, &transferred);
        wait("transferred pending typeahead executed", 5.0, || {
            std::fs::read_to_string(&transfer_output)
                .is_ok_and(|contents| contents == expected_once(&source_cwd))
        });
        assert_eq!(transferred.session_cwd().as_deref(), source_cwd.to_str());
        assert!(std::ptr::eq(&*selected_pane(&destination), &*transferred));
        assert!(tabs::close_tab_for_probe(&destination, 1));

        // Closing removes the registry entry before the worker is released. Its late
        // result still delivers exactly one harmless callback, but can attach no session,
        // execute no typeahead and recreate no display source or activation verifier.
        source.makeKeyAndOrderFront(None);
        let (mut close_gate, closing, close_callbacks) = open_pending(&source);
        cleanup.panes.push(closing.clone());
        let closed_output = source_cwd.join("closed-pending.txt");
        input(
            &closing,
            &format!(
                "printf '%s|once\\n' \"$PWD\" >> {}\n",
                quote(&closed_output)
            ),
        );
        assert!(tabs::close_tab_for_probe(&source, 1));
        assert!(!closing.has_pending_initial_session_for_probe());
        assert!(closing.window().is_none());
        assert!(!closing.display_link_resident_for_test());
        assert!(!closing.display_link_resume_armed_for_test());
        assert!(!closing.display_link_verify_armed_for_test());
        let closed_frames = closing.frame_counts();
        finish_pending_worker(&mut close_gate, close_callbacks, &closing);
        assert!(!closed_output.exists());
        assert_eq!(closing.frame_counts(), closed_frames);
        assert!(!closing.display_link_resident_for_test());
        assert!(!closing.display_link_resume_armed_for_test());
        assert!(!closing.display_link_verify_armed_for_test());
        assert_eq!(tabs::tab_count(&source), 1);
        assert_eq!(mt_shell::view::guard_failures(), guard_before);

        // Keep cleanup deterministic even when the destination was frontmost last.
        source.makeFirstResponder(Some(&source_base));
        destination.makeFirstResponder(Some(&destination_base));
    }
}
