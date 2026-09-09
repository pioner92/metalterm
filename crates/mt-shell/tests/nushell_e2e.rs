//! Nu prompt redraw through the shipped AppKit resize path, without user windows.
#[allow(dead_code)]
mod common;
use common::{Fixture, pump, wait_until};
use mt_core::{Settings, ShellSettings};
use mt_gpu::{DRAWABLE_FORMAT, GpuContext};
use mt_shell::TerminalView;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_foundation::{MainThreadMarker, NSNotFound, NSRange, NSSize, NSString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static PANICS: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn type_text(p: &TerminalView, text: &str) {
    let text = NSString::from_str(text);
    unsafe {
        let _: () = objc2::msg_send![p, insertText: &*text, replacementRange: NSRange::new(NSNotFound as usize, 0)];
    }
}
fn run(p: &TerminalView, text: &str, id: u32) {
    type_text(p, &format!("{text}; print ('DONE_' + '{id}')\r"));
    assert!(
        wait_until(5.0, || p.buffer_occurrences_for_test(&format!("DONE_{id}"))
            > 0),
        "command did not finish: {text}"
    );
    pump(0.1);
}
fn main() {
    if std::env::args().any(|a| a == "--list") {
        println!("nushell_resize: test\nnushell_resize_with_pending_redraws: test");
        return;
    }
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICS.fetch_add(1, Ordering::Relaxed);
        previous_hook(info);
    }));
    let Some(shell) = ["/opt/homebrew/bin/nu", "/usr/local/bin/nu"]
        .into_iter()
        .find(|p| Path::new(p).exists())
    else {
        eprintln!("no nushell; skipping");
        return;
    };
    let scratch = Scratch(std::env::temp_dir().join(format!("mt-nu-e2e-{}-{}",
        std::process::id(), std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())));
    let root = &scratch.0;
    std::fs::create_dir_all(root.join("metalterm")).unwrap();
    std::fs::create_dir_all(root.join("nushell")).unwrap();
    std::fs::write(root.join("nushell/config.nu"),
        "$env.config.show_banner = false\n$env.PROMPT_COMMAND = {|| 'NU_PROMPT___________________________________________'}\n$env.PROMPT_COMMAND_RIGHT = {|| 'NU_RIGHT'}\n").unwrap();
    // A dedicated main-thread harness, before any worker is started.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root);
    }
    mt_core::set_shell_settings(ShellSettings::UserConfig);
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let ctx = GpuContext::new(DRAWABLE_FORMAT).expect("no Metal device");
    let mut passed = 0;
    let mut failed = 0;
    for dock in [false, true] {
        std::fs::write(
            root.join("metalterm/settings.toml"),
            format!("[shell]\ncommand = \"{shell}\"\ninput_dock = {dock}\n"),
        )
        .unwrap();
        mt_gpu::settings_store::replace_for_tests(Settings::load());
        let cases = &[
            (false, false, false),
            (true, false, false),
            (true, true, false),
            (true, true, true),
        ];
        for (index, &(filled, kitty, racing)) in cases.iter().enumerate() {
            let f = Fixture::new(mtm, &ctx, "Nushell resize");
            let panics_before = PANICS.load(Ordering::Relaxed);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert!(wait_until(5.0, || f
                    .pane
                    .buffer_occurrences_for_test("NU_PROMPT")
                    > 0));
                f.window.setContentSize(NSSize::new(1240.0, 772.0));
                pump(0.3);
                run(
                    &f.pane,
                    &format!("$env.config.use_kitty_protocol = {kitty}"),
                    1,
                );
                if filled {
                    run(&f.pane, "1..20 | each {|n| print $n } | ignore", 2);
                }
                let prompts = f.pane.buffer_occurrences_for_test("NU_PROMPT");
                let rights = f.pane.buffer_occurrences_for_test("NU_RIGHT");
                let tokens = f.pane.buffer_occurrences_for_test("TOKEN") + 1;
                type_text(&f.pane, "echo 'TOKEN Привет 世界 🦀'");
                if !racing {
                    pump(0.3);
                }
                for size in [NSSize::new(620.0, 450.0), NSSize::new(1240.0, 772.0)] {
                    f.window.setContentSize(size);
                    pump(0.5);
                    let snapshot = f.pane.resize_snapshot();
                    assert_eq!(snapshot.session_grid, Some(snapshot.grid));
                    assert_eq!(
                        f.pane.buffer_occurrences_for_test("NU_PROMPT"),
                        prompts,
                        "duplicated prompt dock={dock} filled={filled} kitty={kitty} {snapshot:?}"
                    );
                    assert!(f.pane.buffer_occurrences_for_test("NU_RIGHT") <= rights);
                    if size.width < 700.0 {
                        assert_eq!(
                            f.pane.buffer_occurrences_for_test("NU_RIGHT"),
                            0,
                            "right prompt must be repainted away when input no longer fits"
                        );
                    }
                    assert_eq!(f.pane.buffer_occurrences_for_test("TOKEN"), tokens);
                }
                if racing {
                    // Exercise coalescing while the preceding query/repaint is in
                    // flight, including returning to the original grid.
                    for (width, pause) in [
                        (800.0, 0.0),
                        (960.0, 0.005),
                        (700.0, 0.01),
                        (1100.0, 0.0),
                        (620.0, 0.02),
                        (1240.0, 0.0),
                    ] {
                        f.window.setContentSize(NSSize::new(width, 600.0));
                        if pause > 0.0 {
                            pump(pause);
                        }
                    }
                    pump(0.5);
                    assert_eq!(f.pane.buffer_occurrences_for_test("NU_PROMPT"), prompts);
                    assert_eq!(f.pane.buffer_occurrences_for_test("TOKEN"), tokens);
                    // Submission crosses OSC C while resize is still outstanding.
                    f.window.setContentSize(NSSize::new(700.0, 500.0));
                }
                type_text(&f.pane, "\r");
                assert!(
                    wait_until(5.0, || f.pane.buffer_occurrences_for_test("TOKEN")
                        == tokens + 1),
                    "input lost after resize"
                );
            }));
            f.close();
            if result.is_err() || PANICS.load(Ordering::Relaxed) != panics_before {
                // The panic hook preserves the actual assertion. Close the fixture
                // and still exercise the other dock setting; one failure must not
                // silently leave the rest of the acceptance matrix untested.
                eprintln!("FAILED nushell resize dock={dock} case={index} racing={racing}");
                failed += 1;
            } else {
                println!("ok nushell resize dock={dock} case={index} racing={racing}");
                passed += 1;
            }
        }
    }
    assert_eq!(common::live_shells(), 0);
    let ignored = 0;
    let result = if failed == 0 { "ok" } else { "FAILED" };
    println!(
        "test result: {result}. {passed} passed; {failed} failed; {ignored} ignored; 0 measured; 0 filtered out;"
    );
    assert_eq!(failed, 0, "Nushell resize acceptance failures");
}
