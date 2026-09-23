//! What reaches the screen when an existing tab becomes visible again.
//!
//! A hidden pane's layer holds the transparent 1x1 surfaces its drawable retirement
//! presented. Showing the tab used to flush the unhide on its own and present the restore
//! frame asynchronously afterwards, so the window could stand on its bare layer background
//! — the whole substrate, header band included — until the display link's first frame
//! reached the screen 65–80 ms later. Separately, a hidden single-pane tab was treated as an
//! unfocused split, so it came back washed to 50 % and faded in over 200 ms.
//!
//! The invariants, each checked on every switch of a 1-2-3-2-1-2-3-2-1 walk, on a rapid
//! same-turn walk, on closing the selected tab, and on moving a tab to another window:
//! - the incoming pane submits exactly one restore frame, inside the unhide's Core
//!   Animation transaction, never an asynchronous or failed one;
//! - the layer is back on command-buffer presentation when the switch returns;
//! - a hidden single-pane tab carries no unfocused wash, while a split's non-key pane keeps
//!   its wash across the same switches.
//!
//! What the screen shows cannot be asserted here: Metal reports the restore frame as never
//! presented even with the fix, while the flash is gone by eye. The transaction contract is
//! the regression boundary. Needs a real WindowServer and Metal device; the nonactivating
//! window never takes focus.

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("tab_switch_presentation requires the debug-only restore probes");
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
    use objc2::Message;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSScreen, NSView, NSWindow,
        NSWindowStyleMask, NSWindowTabbingMode,
    };
    use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize};

    /// Long enough for retirement to finish and for several 20 Hz model-pump ticks, which
    /// is where the old hidden-tab wash was applied.
    const HIDDEN_DWELL: f64 = 0.35;

    fn pump(seconds: f64) {
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    fn wait(label: &str, seconds: f64, mut condition: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs_f64(seconds);
        while !condition() {
            assert!(Instant::now() < until, "timed out: {label}");
            pump(0.01);
        }
    }

    fn make_window(mtm: MainThreadMarker, slot: f64) -> Retained<NSWindow> {
        let size = NSSize::new(640.0, 360.0);
        let visible = NSScreen::mainScreen(mtm).expect("display").visibleFrame();
        let origin = NSPoint::new(
            visible.origin.x + visible.size.width - size.width - 12.0 - slot * 24.0,
            visible.origin.y + 12.0 + slot * 24.0,
        );
        let window = Retained::into_super(mt_shell::tabwindow::TerminalWindow::new(
            mtm,
            NSRect::new(origin, size),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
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

    /// The fixture window is often covered or on another Space, where AppKit reports it
    /// occluded and every pane would rightly refuse to draw. The override gives each pane
    /// the visible-window witness production gets from the occlusion notification.
    fn witness_visible(pane: &TerminalView) {
        pane.set_window_visible_for_test(true);
        pane.force_active_for_test();
    }

    fn start(pane: &TerminalView, cwd: &Path) {
        witness_visible(pane);
        pane.force_window_key_for_test();
        pane.start_clock_in(Some(cwd));
        pane.start_display_link();
        wait("PTY attached", 10.0, || {
            pane.resize_snapshot().session_grid.is_some()
        });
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

    fn selected_panes(window: &NSWindow) -> Vec<Retained<TerminalView>> {
        let mut panes = Vec::new();
        if let Some(root) = tabs::pane_root(window) {
            collect_panes(&root, &mut panes);
        }
        panes
    }

    fn same(a: &TerminalView, b: &TerminalView) -> bool {
        std::ptr::eq(a, b)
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

    /// Restore-frame counters of every pane, taken before an operation.
    fn frames_of(panes: &[Retained<TerminalView>]) -> Vec<(u32, u32, u32)> {
        panes.iter().map(|pane| pane.restore_frames_for_test()).collect()
    }

    /// The core contract, asserted synchronously when a selection call returns: each pane
    /// in `shown` submitted exactly one transactional restore frame, no pane anywhere
    /// submitted an asynchronous or failed one, and every layer is back on the ordinary
    /// asynchronous presentation path.
    fn assert_transactional(
        label: &str,
        all: &[Retained<TerminalView>],
        before: &[(u32, u32, u32)],
        shown: &[Retained<TerminalView>],
    ) {
        for (index, (pane, before)) in all.iter().zip(before).enumerate() {
            let after = pane.restore_frames_for_test();
            let expected_transactional = if shown.iter().any(|s| same(s, pane)) {
                before.0 + 1
            } else {
                before.0
            };
            assert_eq!(
                after,
                (expected_transactional, before.1, before.2),
                "{label}: pane #{index} restore frames (transactional, asynchronous, failed)"
            );
            assert!(
                !pane.presents_with_transaction_for_test(),
                "{label}: a layer was left on transactional presentation"
            );
        }
    }

    pub fn run() {
        let args: Vec<_> = std::env::args().collect();
        if args.iter().any(|arg| arg == "--list") {
            if !args.iter().any(|arg| arg == "--ignored") {
                println!("tab_switch_presentation: test");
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
        let scratch =
            std::env::temp_dir().join(format!("mt-tab-switch-{}", std::process::id()));
        std::fs::create_dir(&scratch).expect("unique fixture directory");
        let scratch = std::fs::canonicalize(scratch).expect("canonical fixture directory");

        let window = make_window(mtm, 0.0);
        let a = pane(mtm, &context);
        let b = pane(mtm, &context);
        let c = pane(mtm, &context);
        let mut cleanup = Cleanup {
            windows: vec![window.clone()],
            panes: vec![a.clone(), b.clone(), c.clone()],
            scratch,
        };
        let guard_before = mt_shell::view::guard_failures();
        tabs::install(&window, &a, mtm);
        window.makeFirstResponder(Some(&a));
        window.orderFrontRegardless();
        start(&a, &cleanup.scratch);
        assert!(tabs::append_tab(&window, &b, mtm, "switch-b"));
        start(&b, &cleanup.scratch);
        assert!(tabs::append_tab(&window, &c, mtm, "switch-c"));
        start(&c, &cleanup.scratch);
        pump(HIDDEN_DWELL);
        let all = [a.clone(), b.clone(), c.clone()];

        // The walk the flash was reported on. Every return lands on a pane that has been
        // hidden long enough for retirement to leave its transparent 1x1 surfaces.
        for (step, index) in [0usize, 1, 2, 1, 0, 1, 2, 1, 0].into_iter().enumerate() {
            let label = format!("walk step {step} -> tab {}", index + 1);
            let incoming = all[index].clone();
            let already = selected_panes(&window)
                .first()
                .is_some_and(|pane| same(pane, &incoming));
            let before = frames_of(&all);
            assert!(tabs::select_tab(&window, index), "{label}: select");
            if already {
                assert_transactional(&label, &all, &before, &[]);
            } else {
                assert_transactional(&label, &all, &before, std::slice::from_ref(&incoming));
                assert_eq!(
                    incoming.unfocused_wash_for_test(),
                    0.0,
                    "{label}: the returning single-pane tab came back washed"
                );
            }
            witness_visible(&incoming);
            pump(HIDDEN_DWELL);
            for pane in &all {
                assert_eq!(
                    pane.unfocused_wash_for_test(),
                    0.0,
                    "{label}: a hidden single-pane tab is not an unfocused split"
                );
            }
        }
        println!("ok walk 1-2-3-2-1-2-3-2-1 presents every restore frame with its unhide");

        // Several selections inside one main-loop turn: no retirement callback, pump or
        // display-link tick runs between them, so each restore races only the last one.
        for round in 0..6 {
            for index in [1usize, 2, 0] {
                let label = format!("rapid round {round} -> tab {}", index + 1);
                let before = frames_of(&all);
                assert!(tabs::select_tab(&window, index), "{label}: select");
                assert_transactional(&label, &all, &before, std::slice::from_ref(&all[index]));
            }
        }
        witness_visible(&a);
        pump(HIDDEN_DWELL);
        println!("ok same-turn switches stay transactional");

        // A split keeps its own wash: only the pane without the keyboard is dimmed, and a
        // round trip through another tab must neither clear nor add it.
        a.split_for_restoration_probe();
        let split = selected_panes(&window);
        assert_eq!(split.len(), 2, "split produced two panes");
        split.iter().for_each(|pane| witness_visible(pane));
        let key = window
            .firstResponder()
            .and_then(|responder| responder.downcast::<TerminalView>().ok())
            .expect("split key pane");
        let other = split
            .iter()
            .find(|pane| !same(pane, &key))
            .expect("split non-key pane")
            .clone();
        cleanup.panes.push(other.clone());
        wait("split non-key pane washed", 3.0, || {
            other.unfocused_wash_for_test() >= 0.49
        });
        assert_eq!(key.unfocused_wash_for_test(), 0.0, "split key pane is unwashed");
        let all_split = [key.clone(), other.clone(), b.clone(), c.clone()];
        let before = frames_of(&all_split);
        assert!(tabs::select_tab(&window, 1));
        assert_transactional("leave split", &all_split, &before, std::slice::from_ref(&b));
        pump(HIDDEN_DWELL);
        let before = frames_of(&all_split);
        assert!(tabs::select_tab(&window, 0));
        assert_transactional("return to split", &all_split, &before, &split);
        assert_eq!(key.unfocused_wash_for_test(), 0.0, "split key pane came back washed");
        assert!(
            other.unfocused_wash_for_test() >= 0.49,
            "split non-key pane lost its wash across a tab round trip"
        );
        println!("ok split wash survives tab switches; hidden tabs carry none");

        // Closing the selected tab exposes a neighbour in the same commit as the removal.
        assert!(tabs::select_tab(&window, 1));
        witness_visible(&key);
        pump(HIDDEN_DWELL);
        let survivors = [key.clone(), other.clone(), c.clone()];
        let before = frames_of(&survivors);
        assert!(tabs::close_tab_for_probe(&window, 1), "close selected tab");
        let shown = selected_panes(&window);
        assert!(!shown.is_empty(), "a neighbour is selected after close");
        assert_transactional("close selected", &survivors, &before, &shown);
        pump(HIDDEN_DWELL);
        println!("ok closing the selected tab presents its neighbour with the removal");

        // Moving the selected tab to another window exposes the source's neighbour, and the
        // moved tab is attached and selected in the destination.
        let destination = make_window(mtm, 1.0);
        let d = pane(mtm, &context);
        cleanup.windows.push(destination.clone());
        cleanup.panes.push(d.clone());
        tabs::install(&destination, &d, mtm);
        destination.orderFrontRegardless();
        start(&d, &cleanup.scratch);
        assert!(tabs::select_tab(&window, 0));
        witness_visible(&key);
        pump(HIDDEN_DWELL);
        let moved = selected_panes(&window);
        let everyone = [key.clone(), other.clone(), c.clone(), d.clone()];
        let before = frames_of(&everyone);
        assert!(tabs::transfer_tab_id_for_probe(&window, 0, &destination, 1));
        let neighbour = selected_panes(&window);
        for pane in &everyone {
            assert!(
                !pane.presents_with_transaction_for_test(),
                "transfer left a layer on transactional presentation"
            );
        }
        for (pane, before) in everyone.iter().zip(&before) {
            let after = pane.restore_frames_for_test();
            assert_eq!(
                (after.1, after.2),
                (before.1, before.2),
                "transfer: no asynchronous or failed restore frame"
            );
        }
        for pane in &neighbour {
            let index = everyone.iter().position(|p| same(p, pane)).unwrap();
            assert_eq!(
                pane.restore_frames_for_test().0,
                before[index].0 + 1,
                "transfer: the source neighbour restored inside the handoff"
            );
        }
        assert!(
            moved
                .iter()
                .all(|pane| pane.window().is_some_and(|w| w.windowNumber()
                    == destination.windowNumber())),
            "the moved tab lives in the destination"
        );
        pump(HIDDEN_DWELL);
        println!("ok moving a tab presents the source neighbour with the extraction");

        assert_eq!(
            mt_shell::view::guard_failures(),
            guard_before,
            "no AppKit callback panicked"
        );
        drop(cleanup);
        println!("tab_switch_presentation: all invariants hold");
    }
}
