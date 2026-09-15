//! Integration coverage for the production native-tab drag completion router.
//!
//! This intentionally drives the debug probe into `finish_native_tab_drag` rather than
//! modelling its decisions in test code. It covers graph mutations after AppKit has
//! supplied a session endpoint and operation. Physical cursor and NSDraggingSession callback
//! delivery are deliberately not exercised here and remain separate acceptance coverage.

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("native_drag_end requires debug-only observation probes");
}

#[cfg(debug_assertions)]
mod suite {
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
    use mt_shell::{TerminalView, window_background as tabs};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSDragOperation, NSWindow, NSWindowStyleMask,
        NSWindowTabbingMode,
    };
    use objc2_foundation::{
        MainThreadMarker, NSDate, NSNotFound, NSPoint, NSRange, NSRect, NSRunLoop, NSSize, NSString,
    };

    fn pump(seconds: f64) {
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    fn wait(label: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {label}");
            pump(0.02);
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("mt-native-drag-end-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).expect("scratch directory");
        path
    }

    struct ScratchCleanup(PathBuf);

    impl Drop for ScratchCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    fn insert_text(pane: &TerminalView, text: &str) {
        let text = NSString::from_str(text);
        let replacement = NSRange::new(NSNotFound as usize, 0);
        unsafe {
            let _: () = msg_send![pane, insertText: &*text, replacementRange: replacement];
        }
    }

    /// Resolves the active AppKit responder at dispatch time. This intentionally does not
    /// retain the moved pane: a transfer regression that leaves another tab focused must
    /// send its command to that other session and fail the PID assertion below.
    fn insert_text_to_first_responder(window: &NSWindow, text: &str) {
        let pane = window
            .firstResponder()
            .and_then(|responder| responder.downcast::<TerminalView>().ok())
            .expect("TerminalView first responder");
        insert_text(&pane, text);
    }

    fn start_pane(pane: &TerminalView, cwd: &Path) {
        pane.start_clock_in(Some(cwd));
        pane.start_display_link();
        wait("PTY attached", || {
            pane.resize_snapshot().session_grid.is_some()
        });
    }

    fn make_window(mtm: MainThreadMarker, origin: NSPoint) -> Retained<NSWindow> {
        let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
            mtm,
            NSRect::new(origin, NSSize::new(400.0, 240.0)),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
        ));
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        unsafe { window.setReleasedWhenClosed(false) };
        window
    }

    fn make_pane(mtm: MainThreadMarker, context: &Rc<GpuContext>) -> Retained<TerminalView> {
        TerminalView::new(
            mtm,
            NSRect::new(NSPoint::ZERO, NSSize::new(400.0, 240.0)),
            Renderer::new(Rc::clone(context), 2.0).expect("renderer"),
        )
    }

    fn install_visible(
        mtm: MainThreadMarker,
        context: &Rc<GpuContext>,
        origin: NSPoint,
    ) -> (Retained<NSWindow>, Retained<TerminalView>) {
        let window = make_window(mtm, origin);
        let pane = make_pane(mtm, context);
        tabs::install(&window, &pane, mtm);
        window.makeKeyAndOrderFront(None);
        pump(0.05);
        (window, pane)
    }

    fn finish(
        window: &NSWindow,
        endpoint: NSPoint,
        operation: NSDragOperation,
        completed: bool,
        destination_attempted: bool,
        hovered_destination: Option<isize>,
    ) {
        assert!(tabs::finish_native_tab_drag_at_for_probe(
            window,
            endpoint,
            operation,
            completed,
            destination_attempted,
            hovered_destination,
        ));
        pump(0.05);
    }

    const COMPACT_HEADER_LOGICAL_HEIGHT: f64 = 33.6;
    const EXPANDED_HEADER_LOGICAL_HEIGHT: f64 = 45.0;

    fn assert_header_partition(window: &NSWindow, base_height: f64, label: &str) {
        let content = window.contentView().expect("window content view");
        let header = tabs::tab_header_view_for_probe(window).expect("window-owned tab header");
        let pane = tabs::pane_root(window).expect("selected pane root");
        let bounds = content.bounds();
        let header_frame = header.frame();
        let pane_frame = pane.frame();
        let zoom = mt_gpu::settings_store::shared()
            .borrow()
            .get(mt_core::Field::UiZoom)
            .as_float()
            .unwrap_or(1.0);
        let backing_scale = window.backingScaleFactor().max(1.0);
        let expected_height = (base_height * zoom * backing_scale).round() / backing_scale;
        let epsilon = 0.000_1;
        let near = |actual: f64, expected: f64| (actual - expected).abs() <= epsilon;

        assert!(
            near(header_frame.size.height, expected_height)
                && near(header_frame.origin.x, bounds.origin.x)
                && near(header_frame.size.width, bounds.size.width)
                && near(pane_frame.origin.x, bounds.origin.x)
                && near(pane_frame.origin.y, bounds.origin.y)
                && near(pane_frame.size.width, bounds.size.width)
                && near(
                    pane_frame.origin.y + pane_frame.size.height,
                    header_frame.origin.y
                )
                && near(
                    header_frame.origin.y + header_frame.size.height,
                    bounds.origin.y + bounds.size.height
                ),
            "{label}: header/pane must partition the captured content bounds without a gap or overlap; \
             header={header_frame:?}, pane={pane_frame:?}, bounds={bounds:?}, zoom={zoom}, \
             backing_scale={backing_scale}, expected_height={expected_height}"
        );
    }

    pub fn run() {
        mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
        mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::default());
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let context = GpuContext::new(DRAWABLE_FORMAT).expect("Metal device");

        // A one-tab window must stay a one-tab graph and move as the existing NSWindow.
        let (single, single_pane) =
            install_visible(mtm, &context, NSPoint::new(-9_000.0, -9_000.0));
        assert_header_partition(
            &single,
            COMPACT_HEADER_LOGICAL_HEIGHT,
            "initial hidden single tab",
        );
        let single_origin = single.frame().origin;
        let single_id = tabs::tab_deep_link_for_probe(&single, 0);
        assert!(tabs::arm_native_tab_drag_for_probe(&single, 0));
        let single_endpoint = NSPoint::new(single_origin.x + 37.0, single_origin.y - 29.0);
        finish(
            &single,
            single_endpoint,
            NSDragOperation::None,
            false,
            false,
            None,
        );
        assert_eq!(tabs::tab_count(&single), 1);
        assert_eq!(tabs::tab_deep_link_for_probe(&single, 0), single_id);
        assert_eq!(single.frame().origin, single_endpoint);
        assert!(std::ptr::eq(
            &*single_pane.window().expect("single pane owner"),
            &*single
        ));
        single.close();

        // A multi-tab outside drop must detach exactly the captured identity. The original
        // TerminalView is retained and reparented, and the live shell proves it is the same
        // child PID after the move rather than a replacement session.
        let (multi, pane_a) = install_visible(mtm, &context, NSPoint::new(-8_200.0, -9_000.0));
        let pid_dir = scratch("pid");
        let _pid_cleanup = ScratchCleanup(pid_dir.clone());
        let pid_before_file = pid_dir.join("shell-pid-before");
        let pid_after_file = pid_dir.join("shell-pid-after");
        let draft_output = pid_dir.join("dock-draft-output");
        let fresh_output = pid_dir.join("post-reattach-output");
        let draft_marker = format!("__mt_dock_draft_{}__", std::process::id());
        let fresh_marker = format!("__mt_post_reattach_{}__", std::process::id());
        start_pane(&pane_a, &pid_dir);
        insert_text(
            &pane_a,
            &format!("printf '%s' \"$$\" > {}\n", shell_quote(&pid_before_file)),
        );
        wait("shell PID written", || {
            std::fs::read_to_string(&pid_before_file)
                .ok()
                .is_some_and(|pid| !pid.trim().is_empty())
        });
        let pane_b = make_pane(mtm, &context);
        assert!(tabs::append_tab(&multi, &pane_b, mtm, "second"));
        start_pane(&pane_b, &pid_dir);
        assert!(tabs::select_tab(&multi, 0));
        pump(0.05);
        assert_header_partition(
            &multi,
            EXPANDED_HEADER_LOGICAL_HEIGHT,
            "two-tab drag source",
        );
        // Preserve a real shell edit line through both transfer edges. The default Input
        // Dock mirrors this line in normal integration, but this test deliberately proves
        // the authoritative shell/session state rather than treating dock pixels as input.
        insert_text(
            &pane_a,
            &format!("printf '%s|%s\\n' '{}' \"$$\" >> ", draft_marker),
        );
        let a_id = tabs::tab_deep_link_for_probe(&multi, 0);
        let b_id = tabs::tab_deep_link_for_probe(&multi, 1);
        let multi_frame = multi.frame();
        let multi_origin = multi.frame().origin;
        assert!(tabs::arm_native_tab_drag_for_probe(&multi, 0));
        let detached_origin = NSPoint::new(multi_origin.x + 53.0, multi_origin.y + 31.0);
        finish(
            &multi,
            detached_origin,
            NSDragOperation::None,
            false,
            false,
            None,
        );
        let detached = pane_a.window().expect("detached pane owner");
        assert!(!std::ptr::eq(&*detached, &*multi));
        assert_eq!(detached.frame().origin, detached_origin);
        assert_eq!(
            multi.frame(),
            multi_frame,
            "detaching must not resize the source window"
        );
        assert_eq!(tabs::tab_count(&multi), 1);
        assert_eq!(tabs::tab_deep_link_for_probe(&multi, 0), b_id);
        assert_eq!(tabs::tab_count(&detached), 1);
        assert_eq!(tabs::tab_deep_link_for_probe(&detached, 0), a_id);
        assert_header_partition(
            &multi,
            COMPACT_HEADER_LOGICAL_HEIGHT,
            "single survivor after detach",
        );
        assert_header_partition(
            &detached,
            COMPACT_HEADER_LOGICAL_HEIGHT,
            "single detached tab",
        );
        assert!(std::ptr::eq(
            &*pane_a.window().expect("same detached view"),
            &*detached
        ));
        assert!(tabs::transfer_tab_id_for_probe(&detached, 0, &multi, 1));
        pump(0.1);
        assert_eq!(tabs::tab_count(&multi), 2);
        assert_eq!(
            multi.frame(),
            multi_frame,
            "reattaching must not resize the source window"
        );
        assert_header_partition(
            &multi,
            EXPANDED_HEADER_LOGICAL_HEIGHT,
            "two-tab source after reattach",
        );
        assert!(std::ptr::eq(
            &*multi
                .firstResponder()
                .and_then(|responder| responder.downcast::<TerminalView>().ok())
                .expect("reattached pane first responder"),
            &*pane_a
        ));
        insert_text_to_first_responder(&multi, &format!("{}\n", shell_quote(&draft_output)));
        let pid_before = std::fs::read_to_string(&pid_before_file).expect("read PID before");
        let expected_draft = format!("{draft_marker}|{}\n", pid_before.trim());
        wait("shell edit line completed after reattach", || {
            std::fs::read_to_string(&draft_output)
                .ok()
                .is_some_and(|contents| contents == expected_draft)
        });
        insert_text_to_first_responder(
            &multi,
            &format!("printf '%s' \"$$\" > {}\n", shell_quote(&pid_after_file)),
        );
        wait("shell PID after detach", || {
            std::fs::read_to_string(&pid_after_file)
                .ok()
                .is_some_and(|pid| !pid.trim().is_empty())
        });
        let pid_after = std::fs::read_to_string(&pid_after_file).expect("read PID after");
        assert!(
            pid_before.trim().parse::<i32>().is_ok() && pid_before.trim() == pid_after.trim(),
            "detaching must retain the original shell PID: before={pid_before:?}, after={pid_after:?}"
        );
        // A fresh command after the normal run-loop settle must still route to the moved,
        // selected responder, and never to the adjacent tab that received its own PTY.
        pump(0.1);
        insert_text_to_first_responder(
            &multi,
            &format!(
                "printf '%s|%s\\n' '{}' \"$$\" >> {}\n",
                fresh_marker,
                shell_quote(&fresh_output)
            ),
        );
        let expected_fresh = format!("{fresh_marker}|{}\n", pid_before.trim());
        wait("fresh command after reattach", || {
            std::fs::read_to_string(&fresh_output)
                .ok()
                .is_some_and(|contents| contents == expected_fresh)
        });
        assert_eq!(
            std::fs::read_to_string(&draft_output).expect("completed draft output"),
            expected_draft,
            "later commands must not replay the transferred edit line"
        );
        multi.close();

        // Completion, rejection/hover, and a zero screen displacement all return the source
        // graph unchanged. These are distinct branches in the production end-action router.
        for (label, completed, attempted, hovered, operation, dx, dy) in [
            (
                "completed",
                true,
                false,
                None,
                NSDragOperation::Move,
                42.0,
                0.0,
            ),
            (
                "rejected",
                false,
                true,
                Some(42),
                NSDragOperation::None,
                42.0,
                0.0,
            ),
            (
                "at-start",
                false,
                false,
                None,
                NSDragOperation::None,
                0.0,
                0.0,
            ),
        ] {
            let (window, pane) = install_visible(mtm, &context, NSPoint::new(-7_400.0, -9_000.0));
            let other = make_pane(mtm, &context);
            assert!(tabs::append_tab(&window, &other, mtm, label));
            let ids = (
                tabs::tab_deep_link_for_probe(&window, 0),
                tabs::tab_deep_link_for_probe(&window, 1),
            );
            let origin = window.frame().origin;
            assert!(tabs::arm_native_tab_drag_for_probe(&window, 0));
            finish(
                &window,
                NSPoint::new(origin.x + dx, origin.y + dy),
                operation,
                completed,
                attempted,
                hovered,
            );
            assert_eq!(tabs::tab_count(&window), 2, "{label}");
            assert_eq!(tabs::tab_deep_link_for_probe(&window, 0), ids.0, "{label}");
            assert_eq!(tabs::tab_deep_link_for_probe(&window, 1), ids.1, "{label}");
            assert_eq!(window.frame().origin, origin, "{label}");
            assert!(std::ptr::eq(
                &*pane.window().expect("source pane owner"),
                &*window
            ));
            window.close();
        }

        // A hidden or closed source is never resurrected or detached by a late callback.
        let (hidden, hidden_pane) =
            install_visible(mtm, &context, NSPoint::new(-6_600.0, -9_000.0));
        let hidden_origin = hidden.frame().origin;
        assert!(tabs::arm_native_tab_drag_for_probe(&hidden, 0));
        hidden.orderOut(None);
        finish(
            &hidden,
            NSPoint::new(hidden_origin.x + 40.0, hidden_origin.y),
            NSDragOperation::None,
            false,
            false,
            None,
        );
        assert!(!hidden.isVisible());
        assert_eq!(tabs::tab_count(&hidden), 1);
        assert!(std::ptr::eq(
            &*hidden_pane.window().expect("hidden pane owner"),
            &*hidden
        ));
        hidden.close();

        let (closed, closed_pane) =
            install_visible(mtm, &context, NSPoint::new(-5_800.0, -9_000.0));
        let closed_origin = closed.frame().origin;
        assert!(tabs::arm_native_tab_drag_for_probe(&closed, 0));
        closed.close();
        // Closing already clears the live drag token. There is deliberately no
        // active record for the state-setting probe to match; deliver the late
        // completion through the raw production callback probe as well.
        assert!(!tabs::finish_native_tab_drag_at_for_probe(
            &closed,
            NSPoint::new(closed_origin.x + 40.0, closed_origin.y),
            NSDragOperation::None,
            false,
            false,
            None,
        ));
        assert!(tabs::finish_native_tab_drag_for_probe(&closed));
        pump(0.05);
        assert!(!closed.isVisible());
        assert!(!closed_pane.display_link_resident_for_test());

        println!("ok native drag end routing");
    }
}

#[cfg(debug_assertions)]
fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("native_drag_end: test");
        }
        return;
    }
    suite::run();
}
