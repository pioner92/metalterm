//! Input-method text in the find panel: Hangul composes into the query, and no panel text
//! ever reaches the pty — including a composition left open when the panel closes.
//!
//! `harness = false` keeps AppKit on the main thread. The window is offscreen under a
//! prohibited activation policy. Callbacks are sent straight to the pane's
//! `NSTextInputClient`, the calls a Korean input method makes, so no system input source
//! is needed. The pty is observed through the renderer's debug input-byte counter, which
//! sees `insertText:` and `on_key` alike; a control checks the terminal path still counts.

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("overlay_ime requires debug-only probes");
}

#[cfg(debug_assertions)]
fn main() {
    suite::run();
}

#[cfg(debug_assertions)]
mod suite {
    use std::rc::Rc;

    use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};
    use mt_shell::TerminalView;
    use objc2::{MainThreadOnly, msg_send};
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent,
        NSEventModifierFlags, NSEventType, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{MainThreadMarker, NSNotFound, NSPoint, NSRange, NSRect, NSSize, NSString};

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

    struct Fixture {
        window: Retained<NSWindow>,
        pane: Retained<TerminalView>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.window.close();
        }
    }

    fn fixture(mtm: MainThreadMarker, context: &Rc<GpuContext>) -> Fixture {
        let frame = NSRect::new(NSPoint::new(-9_000.0, -9_000.0), NSSize::new(640.0, 360.0));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        let renderer =
            Renderer::new(Rc::clone(context), window.backingScaleFactor()).expect("renderer");
        let pane = TerminalView::new(
            mtm,
            NSRect::new(NSPoint::ZERO, window.contentLayoutRect().size),
            renderer,
        );
        window.setContentView(Some(&pane));
        window.makeFirstResponder(Some(&pane));
        Fixture { window, pane }
    }

    fn none() -> NSRange {
        NSRange::new(NSNotFound as usize, 0)
    }

    fn mark(pane: &TerminalView, text: &str) {
        let text = NSString::from_str(text);
        let selected = NSRange::new(text.length(), 0);
        unsafe {
            let _: () = msg_send![
                pane,
                setMarkedText: &*text,
                selectedRange: selected,
                replacementRange: none()
            ];
        }
    }

    fn insert(pane: &TerminalView, text: &str) {
        let text = NSString::from_str(text);
        unsafe {
            let _: () = msg_send![pane, insertText: &*text, replacementRange: none()];
        }
    }

    fn unmark(pane: &TerminalView) {
        unsafe {
            let _: () = msg_send![pane, unmarkText];
        }
    }

    fn has_marked(pane: &TerminalView) -> bool {
        unsafe { msg_send![pane, hasMarkedText] }
    }

    fn key(
        pane: &TerminalView,
        window: &NSWindow,
        chars: &str,
        key_code: u16,
        flags: NSEventModifierFlags,
        repeat: bool,
    ) {
        pane.keyDown(&event(window, chars, key_code, flags, repeat));
    }

    fn event(
        window: &NSWindow,
        chars: &str,
        key_code: u16,
        flags: NSEventModifierFlags,
        repeat: bool,
    ) -> Retained<NSEvent> {
        let text = NSString::from_str(chars);
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::ZERO,
            flags,
            0.0,
            window.windowNumber(),
            None,
            &text,
            &text,
            repeat,
            key_code,
        )
        .expect("key event")
    }

    fn pty() -> usize {
        Renderer::input_bytes_for_probe()
    }

    fn open_find(pane: &TerminalView) {
        if !pane.overlay_has_focus_for_probe() {
            pane.toggle_find_for_probe();
        }
    }

    fn close_find(pane: &TerminalView) {
        if pane.overlay_has_focus_for_probe() {
            pane.toggle_find_for_probe();
        }
    }

    /// 2-Set Korean typing `하이`: each jamo re-marks the syllable, the next syllable's
    /// first jamo commits the previous one, and the query is live at every step.
    fn hangul_composes_into_the_query(mtm: MainThreadMarker, cx: &Rc<GpuContext>, r: &mut Report) {
        let f = fixture(mtm, cx);
        open_find(&f.pane);
        let before = pty();
        let mut steps = Vec::new();
        for jamo in ["ㅎ", "하", "항"] {
            mark(&f.pane, jamo);
            steps.push(f.pane.find_query_for_probe());
        }
        insert(&f.pane, "하");
        mark(&f.pane, "이");
        steps.push(f.pane.find_query_for_probe());
        unmark(&f.pane);
        let query = f.pane.find_query_for_probe();
        r.expect(
            "Hangul composes into the find query step by step",
            steps == ["ㅎ", "하", "항", "하이"] && query == "하이" && !has_marked(&f.pane),
            format!("steps={steps:?} final={query:?} marked={}", has_marked(&f.pane)),
        );
        // `unmarkText` makes the syllable final: the next composition must append to it.
        mark(&f.pane, "가");
        mark(&f.pane, "");
        let after = f.pane.find_query_for_probe();
        r.expect(
            "unmark keeps the syllable as committed text",
            after == "하이",
            format!("after a new, abandoned composition: {after:?}"),
        );
        r.expect(
            "a panel composition writes nothing to the pty and shows no terminal preedit",
            pty() == before && f.pane.terminal_preedit_for_probe().is_empty(),
            format!("pty bytes {} -> {}", before, pty()),
        );
        close_find(&f.pane);
        insert(&f.pane, "x");
        r.expect(
            "control: with the panel closed, committed text still reaches the pty",
            pty() == before + 1,
            format!("pty bytes {} -> {}", before, pty()),
        );
    }

    /// Korean keeps the last syllable marked until the next key, so `⌘G` right after
    /// typing is the ordinary flow. The step must not double the syllable when the input
    /// method commits it afterwards.
    fn a_step_mid_syllable_keeps_the_query(
        mtm: MainThreadMarker,
        cx: &Rc<GpuContext>,
        r: &mut Report,
    ) {
        let f = fixture(mtm, cx);
        open_find(&f.pane);
        mark(&f.pane, "하");
        insert(&f.pane, "하");
        mark(&f.pane, "이");
        let chord = event(&f.window, "g", 5, NSEventModifierFlags::Command, false);
        let claimed = f.pane.performKeyEquivalent(&chord);
        insert(&f.pane, "이");
        let query = f.pane.find_query_for_probe();
        r.expect(
            "⌘G while the last syllable is marked leaves one copy of it",
            query == "하이" && f.pane.overlay_has_focus_for_probe(),
            format!("claimed={claimed} query={query:?}"),
        );
    }

    /// Two panes, each with Find open: a composition started in the second takes the slot,
    /// so the first pane's unfinished syllable is abandoned. Its next key must remove it
    /// from that pane's query rather than leave a stale tail behind.
    fn another_panes_composition_clears_the_abandoned_tail(
        mtm: MainThreadMarker,
        cx: &Rc<GpuContext>,
        r: &mut Report,
    ) {
        let a = fixture(mtm, cx);
        let b = fixture(mtm, cx);
        open_find(&a.pane);
        open_find(&b.pane);
        mark(&a.pane, "하");
        mark(&b.pane, "이");
        let before = pty();
        key(&a.pane, &a.window, "\u{f701}", 125, NSEventModifierFlags::empty(), false);
        let query = a.pane.find_query_for_probe();
        r.expect(
            "a syllable abandoned to another pane leaves the first pane's query on its next key",
            query.is_empty() && !has_marked(&a.pane) && pty() == before,
            format!("query={query:?} marked={} pty {} -> {}", has_marked(&a.pane), before, pty()),
        );
    }

    /// A click or ⌘F closes the panel mid-syllable; the input method's late commit and
    /// unmark must go nowhere, and the next key must start clean in the terminal.
    fn a_closed_panel_drops_its_composition(
        mtm: MainThreadMarker,
        cx: &Rc<GpuContext>,
        r: &mut Report,
    ) {
        let f = fixture(mtm, cx);
        open_find(&f.pane);
        mark(&f.pane, "하");
        close_find(&f.pane);
        let before = pty();
        insert(&f.pane, "하");
        r.expect(
            "a late commit after the panel closed reaches neither the pty nor the query",
            pty() == before && f.pane.find_query_for_probe().is_empty() && !has_marked(&f.pane),
            format!(
                "pty {} -> {} query={:?} marked={}",
                before,
                pty(),
                f.pane.find_query_for_probe(),
                has_marked(&f.pane)
            ),
        );

        open_find(&f.pane);
        mark(&f.pane, "하");
        close_find(&f.pane);
        unmark(&f.pane);
        r.expect(
            "a late unmark after the panel closed writes nothing",
            pty() == before && !has_marked(&f.pane),
            format!("pty {} -> {}", before, pty()),
        );

        open_find(&f.pane);
        mark(&f.pane, "하");
        close_find(&f.pane);
        // Escape reaches the shell as its one byte; the dropped syllable's three do not.
        key(&f.pane, &f.window, "\u{1b}", 53, NSEventModifierFlags::empty(), false);
        r.expect(
            "the next key discards a composition its panel no longer owns",
            pty() == before + 1
                && !has_marked(&f.pane)
                && f.pane.terminal_preedit_for_probe().is_empty(),
            format!("pty {} -> {} marked={}", before, pty(), has_marked(&f.pane)),
        );
    }

    /// ⌘F over a half-typed shell syllable: it must not land in the field, and it must
    /// not be sent to the shell behind the panel either.
    fn a_shell_composition_stays_out_of_the_panel(
        mtm: MainThreadMarker,
        cx: &Rc<GpuContext>,
        r: &mut Report,
    ) {
        let f = fixture(mtm, cx);
        mark(&f.pane, "하");
        let shown = f.pane.terminal_preedit_for_probe();
        open_find(&f.pane);
        let before = pty();
        insert(&f.pane, "하");
        r.expect(
            "a shell composition committed after ⌘F reaches neither the query nor the pty",
            shown == "하"
                && f.pane.find_query_for_probe().is_empty()
                && pty() == before
                && f.pane.terminal_preedit_for_probe().is_empty(),
            format!(
                "shown={shown:?} query={:?} pty {} -> {}",
                f.pane.find_query_for_probe(),
                before,
                pty()
            ),
        );
    }

    /// Keys the panel already handled keep their meaning, and a held key still repeats.
    fn panel_keys_are_unchanged(mtm: MainThreadMarker, cx: &Rc<GpuContext>, r: &mut Report) {
        let f = fixture(mtm, cx);
        open_find(&f.pane);
        let before = pty();
        key(&f.pane, &f.window, "a", 0, NSEventModifierFlags::empty(), false);
        let typed = f.pane.find_query_for_probe();
        key(&f.pane, &f.window, "a", 0, NSEventModifierFlags::empty(), true);
        let repeated = f.pane.find_query_for_probe();
        r.expect(
            "a typed key and its OS repeat both land in the query",
            typed.chars().count() == 1 && repeated.chars().count() == 2,
            format!("typed={typed:?} repeated={repeated:?}"),
        );
        key(&f.pane, &f.window, "\u{7f}", 51, NSEventModifierFlags::Command, false);
        let cleared = f.pane.find_query_for_probe();
        key(&f.pane, &f.window, "\u{1b}", 53, NSEventModifierFlags::empty(), false);
        r.expect(
            "⌘⌫ still clears the query and esc still closes the panel",
            cleared.is_empty() && !f.pane.overlay_has_focus_for_probe(),
            format!("after ⌘⌫ {cleared:?}, focused={}", f.pane.overlay_has_focus_for_probe()),
        );
        r.expect(
            "no panel key wrote to the pty",
            pty() == before,
            format!("pty {} -> {}", before, pty()),
        );
    }

    pub fn run() {
        let args: Vec<_> = std::env::args().collect();
        if args.iter().any(|arg| arg == "--list") {
            if !args.iter().any(|arg| arg == "--ignored") {
                println!("overlay_ime: test");
            }
            return;
        }
        mt_core::set_shell_settings(mt_core::ShellSettings::Defaults);
        mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::default());
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        let context = GpuContext::new(DRAWABLE_FORMAT).expect("Metal device");
        let guard_before = mt_shell::view::guard_failures();
        let mut report = Report::default();

        hangul_composes_into_the_query(mtm, &context, &mut report);
        a_step_mid_syllable_keeps_the_query(mtm, &context, &mut report);
        a_closed_panel_drops_its_composition(mtm, &context, &mut report);
        another_panes_composition_clears_the_abandoned_tail(mtm, &context, &mut report);
        a_shell_composition_stays_out_of_the_panel(mtm, &context, &mut report);
        panel_keys_are_unchanged(mtm, &context, &mut report);

        let guard_after = mt_shell::view::guard_failures();
        report.expect(
            "no AppKit callback failed behind guard()",
            guard_after == guard_before,
            format!("guard failures {guard_before} -> {guard_after}"),
        );
        if !report.failures.is_empty() {
            eprintln!("{} failure(s)", report.failures.len());
            std::process::exit(1);
        }
    }
}
