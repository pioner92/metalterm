#![cfg(test)]

use super::*;

/// What a real drag actually delivers: the steps move the geometry, and mouse-up
/// arrives at a size the model already has.
///
/// Recorded because it decides what this effect is worth. The settle animates the
/// distance between two layouts, and by the time the drag ends there is none left —
/// the live rewrap already spent it, one step at a time.
/// `shell.working_directory` reaches the directory a session is actually started in.
///
/// `session_start_dir` **is** that directory: `start_session_in` computes it and hands
/// the result straight to `Session::spawn_in`, whose own `chdir` is already witnessed
/// by `session.rs`'s `a_session_starts_its_shell_where_it_was_told_to`. So this
/// measures the half that is new, driven through the settings store rather than by
/// calling the policy with a string — a test that passed the chip in by hand would not
/// notice a field wired to the wrong key.
///
/// The store is a `thread_local`, and libtest gives each test its own thread, so
/// `replace_for_tests` here cannot reach a neighbouring test. It is also what keeps
/// this off the developer's real config: a `Settings::default()` has no path, so its
/// writes go nowhere.
#[test]
fn the_working_directory_policy_decides_where_a_session_is_started() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let root = std::env::temp_dir().join(format!("mt-cwd-policy-{}", std::process::id()));
    let repo = root.join("repo");
    let deep = repo.join("crates").join("mt-gpu");
    std::fs::create_dir_all(&deep).expect("could not build the probe tree");
    // A `.git` **file**, not a directory: that is what a worktree and a submodule have,
    // and this repository is itself checked out through worktrees.
    std::fs::write(repo.join(".git"), "gitdir: /elsewhere\n").expect("could not mark the repo");
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let set = |chip: &str| {
        renderer.settings.borrow_mut().set(
            mt_core::Field::ShellWorkingDirectory,
            &mt_core::Value::Text(String::from(chip)),
        );
    };

    // The default is what the build did before this row existed.
    assert_eq!(
        mt_core::Field::ShellWorkingDirectory.default_value(),
        mt_core::Value::Text(String::from("same"))
    );
    set("same");
    assert_eq!(
        renderer.session_start_inheritance_hint(Some(&deep)),
        Some(deep.clone()),
        "a pending same-policy tab did not publish its inherited directory"
    );
    assert_eq!(
        renderer.session_start_dir(Some(&deep)),
        Some(deep.clone()),
        "`same` did not keep the directory it inherited"
    );

    set("home");
    assert_eq!(
        renderer.session_start_inheritance_hint(Some(&deep)),
        home,
        "a pending home-policy tab leaked the source directory"
    );
    assert_eq!(
        renderer.session_start_dir(Some(&deep)),
        home,
        "`home` did not ignore the inherited directory"
    );

    set("repo");
    assert_eq!(
        renderer.session_start_inheritance_hint(Some(&deep)),
        Some(deep.clone()),
        "the pending repo hint performed work or lost its authoritative seed"
    );
    assert_eq!(
        renderer.session_start_dir(Some(&deep)),
        Some(repo.clone()),
        "`repo` did not walk up to the directory holding `.git`"
    );
    // Nothing above it is a repository, so it falls back to `same` rather than
    // climbing to `/`.
    assert_eq!(
        renderer.session_start_dir(Some(&root)),
        Some(root.clone()),
        "`repo` with no repository above it did not fall back to the inherited directory"
    );

    // §7's unknown-chip rule, and the control that the three answers above are the
    // setting's doing rather than three readings of the same code path.
    set("somewhere-else");
    assert_eq!(
        renderer.session_start_dir(Some(&deep)),
        Some(deep.clone()),
        "an unknown chip did not fall back to the row's default"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// **`R7-02b-01` — H13's unsolicited half, end to end.** `mt-core`'s primitive has
/// been complete and guarded since `R7-02b` and nothing called it, so `?996n` answered
/// the model's default whatever the palette was and a `?2031h` program heard nothing
/// on a flip. This is the wiring, measured where it lands: on the pty.
///
/// Three readings, and the first two are the controls. **Before any program asks,
/// a theme flip writes nothing** — a shell at a prompt must not have `\x1b[?997;1n`
/// printed at it. **After `?2031h`, a flip writes the report.** And **a flip between
/// two palettes of the same polarity writes nothing more**, which is the dedup that
/// makes the bit rather than the theme the unit.
#[test]
fn a_theme_flip_reports_the_colour_scheme_only_to_a_program_that_asked() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);

    // Both poles are shipped palettes now. This used to invert one by hand and say so:
    // every palette in `THEMES` was dark, so wired correctly the whole mechanism
    // reported nothing on a real theme switch, because a user could not reach a light
    // palette to switch to. `MATERIALS_LIGHT.md`'s four are that palette, so the flip
    // this test was written for is finally a flip a user can perform.
    let themes = mt_core::THEMES;
    let dark = themes[0];
    let other_dark = themes
        .iter()
        .find(|t| t.is_dark() && t.key != dark.key)
        .copied()
        .expect("a second dark palette");
    let light = themes
        .iter()
        .find(|t| !t.is_dark())
        .copied()
        .expect("a light palette");
    assert!(
        dark.is_dark() && !light.is_dark(),
        "the two poles must actually differ"
    );

    // The control: `reported_color_scheme` stays `None` while no program has asked,
    // however many times the palette moves.
    renderer.set_theme(dark);
    renderer.set_theme(light);
    assert_eq!(
        renderer.reported_color_scheme, None,
        "a flip reported a scheme to a program that never asked for one"
    );

    // The program asks.
    let mut clock = 1.0;
    renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[?2031h");
    clock += 1.0;
    renderer.poll_session(clock);
    assert!(
        renderer
            .session
            .as_ref()
            .unwrap()
            .color_scheme_report()
            .is_some(),
        "the mode did not reach the model — the rest of this test would measure nothing"
    );

    renderer.set_theme(dark);
    assert_eq!(
        renderer.reported_color_scheme,
        Some(true),
        "a flip to a dark palette must report dark"
    );
    renderer.set_theme(light);
    assert_eq!(
        renderer.reported_color_scheme,
        Some(false),
        "a flip to a light palette must report light"
    );

    // **The dedup, measured on the write rather than on the recorded bit.** The bit is
    // set either way, so reading it cannot tell a suppressed report from a sent one —
    // an injection that removed the dedup passed a test written that way (METHOD §5).
    // `report_color_scheme` answers whether bytes went out, which is `report_focus`'s
    // own signature and the only thing that separates the two states.
    renderer.set_theme(dark);
    assert!(
        !renderer.report_color_scheme(true),
        "a second dark palette must send nothing: twenty-two palettes are two answers"
    );
    assert!(
        renderer.report_color_scheme(false),
        "the opposite polarity must still send — the control for the assertion above"
    );
    renderer.set_theme(other_dark);
    assert_eq!(
        renderer.reported_color_scheme,
        Some(true),
        "and the recorded bit still follows the palette"
    );

    // And the value the *query* answers follows the palette, which is the half that
    // was wrong before this wiring: `?996n` used to answer dark whatever was on screen.
    renderer.set_theme(light);
    renderer.session.as_mut().unwrap().feed_bytes(b"\x1b[?996n");
    clock += 1.0;
    renderer.poll_session(clock);
    assert_eq!(
        renderer.session.as_ref().unwrap().color_scheme_report(),
        Some(&b"\x1b[?997;2n"[..]),
        "the query must answer the palette actually in force"
    );
}

/// **The shell half of I14 and H12, which nothing witnessed until an injection said so.**
/// `mt-core`'s side is complete and guarded; this is the half that makes it true — the
/// cell metrics reaching the model on every reshape, and the `?2048` report leaving on
/// the same edge `SIGWINCH` does. Both lines survived a full gate when deleted, which
/// is precisely the defect `R7-02b-01` exists to fix one row over: a guarded primitive
/// with a trigger nobody measures.
///
/// Measured on state a reader can see, not on the write itself: `Session::cell_size`
/// for the push, and `Renderer::reported_in_band_size` — which is only ever set when
/// bytes were actually accepted by the pty — for the emit.
#[test]
fn a_reshape_pushes_the_cell_metrics_and_reports_in_band_when_asked() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);
    renderer.adopt_session_settings();

    // **The push.** The metrics must be the layout's, and they must be non-zero — a
    // test that only asserted equality would pass against two zeros.
    let expected = (renderer.layout.cell_w as u16, renderer.layout.cell_h as u16);
    assert!(
        expected.0 > 0 && expected.1 > 0,
        "the layout has no cell size to push"
    );
    assert_eq!(
        renderer.session.as_ref().unwrap().cell_size(),
        expected,
        "the session start did not push the cell metrics"
    );
    // **And they follow a reshape rather than being a one-off at startup**, which needs
    // a change that actually moves the cell: a window drag at one font size leaves
    // `cell_w`/`cell_h` exactly where they were, so asserting after one cannot tell the
    // reshape push from the startup push. An injection that deleted the reshape push
    // passed a test written that way. A font size is the change that moves it.
    renderer.set_font_size(20.0);
    let after = (renderer.layout.cell_w as u16, renderer.layout.cell_h as u16);
    assert_ne!(
        after, expected,
        "the font change did not move the cell — no delta to measure"
    );
    assert_eq!(
        renderer.session.as_ref().unwrap().cell_size(),
        after,
        "a reshape did not push the new cell metrics"
    );
    // The derived text area is the cell metrics times the grid, which is what makes
    // `CSI 14 t` and the report agree with `CSI 16 t` — the identity, at the seam.
    let (rows, cols, height, width) = renderer.session.as_ref().unwrap().in_band_size();
    assert_eq!((height, width), (rows * after.1, cols * after.0));

    // **The emit.** The control first: no program has asked, so a reshape reports
    // nothing however far the window moves.
    renderer.resize(1000.0, 650.0, 2.0);
    assert_eq!(
        renderer.reported_in_band_size, None,
        "a reshape reported in band to a program that never asked"
    );

    let mut clock = 1.0;
    renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[?2048h");
    clock += 1.0;
    renderer.poll_session(clock);
    assert!(
        renderer
            .session
            .as_ref()
            .unwrap()
            .wants_in_band_size_reports(),
        "the mode did not reach the model — the rest of this test would measure nothing"
    );

    renderer.resize(760.0, 520.0, 2.0);
    let reported = renderer
        .reported_in_band_size
        .expect("a reshape must report in band");
    assert_eq!(
        reported,
        renderer.session.as_ref().unwrap().in_band_size(),
        "the reported geometry is not the one the model would describe"
    );
    assert!(
        reported.2 > 0 && reported.3 > 0,
        "the report carried no pixels"
    );

    // The dedup: a reshape that lands on the same geometry is not a resize to narrate.
    renderer.resize(760.0, 520.0, 2.0);
    assert_eq!(renderer.reported_in_band_size, Some(reported));
}

/// Buffer lift's `off` chip owns both sides of the live transition: it prevents new
/// displacement from arming motion and atomically lands a lift already on screen.
#[test]
fn buffer_lift_off_lands_inflight_motion_and_does_not_rearm_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.motion_enabled = true;

    let mode = |renderer: &mut Renderer, chip: &str| {
        renderer.apply_setting(
            mt_core::Field::FeedLift,
            &mt_core::Value::Text(String::from(chip)),
        );
    };

    mode(&mut renderer, "smooth");
    renderer.scroll.note_feed(1.0, 1.0, false);
    renderer.apply_scroll(1.0);
    assert!(renderer.scroll.feed_is_animating());
    assert!(
        (renderer.feed_origin() - renderer.content_origin()).abs() > 1.0,
        "the setup did not put a live lift on screen"
    );

    mode(&mut renderer, "off");
    assert_eq!(renderer.motion.feed_lift, variants::FeedLift::Off);
    assert!(!renderer.scroll.feed_is_animating());
    assert_eq!(renderer.scroll.feed_offset(), 0.0);
    assert!(
        (renderer.feed_origin() - renderer.content_origin()).abs() < f64::EPSILON,
        "switching off left the row buffer at its transient lifted position"
    );

    // A disabled frame still updates the settled-origin baseline. Re-enabling must not
    // animate the displacement that happened while the control was off.
    renderer.last_content_origin = Some(renderer.content_origin() - renderer.layout.cell_h);
    renderer.note_feed_displacement(2.0);
    assert!(!renderer.scroll.feed_is_animating());
    mode(&mut renderer, "smooth");
    renderer.note_feed_displacement(3.0);
    assert!(
        !renderer.scroll.feed_is_animating(),
        "re-enabling replayed displacement accumulated while Buffer lift was off"
    );

    // A later displacement uses the selected mode normally; this is the positive control
    // that distinguishes a working Off gate from a renderer that can no longer lift.
    renderer.last_content_origin = Some(renderer.content_origin() - renderer.layout.cell_h);
    renderer.note_feed_displacement(4.0);
    assert!(renderer.scroll.feed_is_animating());

    mode(&mut renderer, "spring");
    assert_eq!(renderer.motion.feed_lift, variants::FeedLift::Spring);
}

/// The Erase row is the switch as well as the mode: its `off` chip is what used to be
/// the `Decay` toggle.
///
/// `shatter` is the control. A `flags_mask` stuck with `fx::DECAY` clear would pass the
/// `off` half on its own and look exactly like a working chip — and the unknown-chip
/// case is here for the opposite failure: §7 resolves a value this build does not know
/// to the row's own default, so a typo in the file must leave decay *on*, never off.
#[test]
fn the_erase_rows_off_chip_is_what_switches_decay_off() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let mode = |renderer: &mut Renderer, chip: &str| {
        renderer.apply_setting(
            mt_core::Field::DecayMode,
            &mt_core::Value::Text(String::from(chip)),
        );
    };

    mode(&mut renderer, "shatter");
    assert_eq!(renderer.motion.decay, variants::Decay::Shatter);
    assert!(
        renderer.flags_mask & fx::DECAY != 0,
        "a named mode left the effect switched off"
    );

    mode(&mut renderer, "off");
    assert_eq!(renderer.motion.decay, variants::Decay::Off);
    assert_eq!(
        renderer.flags_mask & fx::DECAY,
        0,
        "`off` did not switch the effect off"
    );
    assert!(
        renderer.decay.particles().is_empty(),
        "`off` left a burst running that the user asked to stop"
    );

    mode(&mut renderer, "no such chip");
    assert!(
        renderer.flags_mask & fx::DECAY != 0,
        "a chip this build has never heard of read as `off` rather than as the default"
    );

    // `settings.fx.decay` on the command palette flips the flag directly, so `off` on
    // the row and the flag set is a state a user can actually reach. It must still be
    // off: a spawn here would carry `Decay::Off`'s code into a shader that has no case
    // for it.
    mode(&mut renderer, "off");
    renderer.motion_enabled = true;
    renderer.flags_mask |= fx::DECAY;
    assert!(
        !renderer.decay_enabled(),
        "the palette's `toggle decay` overrode the row's own `off`"
    );
}

/// The `write` half is its own control: without it, a gate stuck at `None` would pass
/// the `off` half and look exactly like a working setting.
/// `clipboard.osc52` reaches the thing it controls, which is the pasteboard route and
/// not the settings file.
///
/// The measurement is `take_clipboard_request` — the only way an OSC 52 write ever
/// leaves this crate — with a request the parser really produced, under each policy.
/// A round trip through `Settings` would prove nothing: the failure mode this row
/// exists to avoid is a setting that persists and changes nothing.
#[test]
fn the_osc_52_policy_decides_whether_a_clipboard_write_leaves_the_renderer() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);
    // "hello" in base64, the same bytes `term.rs`'s own OSC 52 test uses.
    let osc52 = b"\x1b]52;c;aGVsbG8=\x07";
    // `feed_bytes` queues on the reader thread's own path; `poll_session` is what
    // runs the parser over it.
    let mut clock = 1.0;
    let mut feed = |renderer: &mut Renderer| {
        renderer.session.as_mut().unwrap().feed_bytes(osc52);
        clock += 1.0;
        renderer.poll_session(clock);
    };

    renderer.apply_setting(
        mt_core::Field::ClipboardOsc52,
        &mt_core::Value::Text(String::from("write")),
    );
    assert!(renderer.clipboard_write_allowed());
    feed(&mut renderer);
    assert_eq!(
        renderer.take_clipboard_request().as_deref(),
        Some("hello"),
        "`write` did not let an OSC 52 write out"
    );

    renderer.apply_setting(
        mt_core::Field::ClipboardOsc52,
        &mt_core::Value::Text(String::from("off")),
    );
    assert!(!renderer.clipboard_write_allowed());
    feed(&mut renderer);
    assert_eq!(
        renderer.take_clipboard_request(),
        None,
        "`off` let an OSC 52 write reach the pasteboard"
    );
    // Taken and dropped, not left pending: switching back must not hand over the
    // request the previous policy refused.
    renderer.apply_setting(
        mt_core::Field::ClipboardOsc52,
        &mt_core::Value::Text(String::from("write")),
    );
    assert_eq!(
        renderer.take_clipboard_request(),
        None,
        "a write refused under `off` was queued rather than dropped"
    );

    // §7's unknown-chip rule: a value this build does not know reads as the row's own
    // default, which is `write`. It must not be treated as a third, unbuilt policy —
    // and in particular a hand-written `read` does not enable a read path that does
    // not exist.
    renderer.apply_setting(
        mt_core::Field::ClipboardOsc52,
        &mt_core::Value::Text(String::from("read")),
    );
    assert!(
        renderer.clipboard_write_allowed(),
        "an unknown chip did not fall back to the row's default"
    );
}

/// A `BEL` byte reaches the shell as one ring, and only while the row asks for it.
///
/// Fed through the parser rather than by setting the flag, because the row is about the
/// whole path — `term.rs` sets `state.bell`, `Session` takes it into `Update::bell`,
/// and this is what turns that into something `mt-shell` performs. The `off` half is
/// the one that matters most: a bell latched under `off` and handed over by a later
/// switch to `audible` is the failure `take_clipboard_request`'s test already names
/// ("taken and dropped, not left pending"), one setting over (`R9e-05`).
#[test]
fn a_bel_rings_once_and_only_while_the_row_is_on() {
    use mt_core::settings::BellMode;
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);
    let mut clock = 1.0;
    let mut ring = |renderer: &mut Renderer, times: usize| {
        for _ in 0..times {
            renderer.session.as_mut().unwrap().feed_bytes(b"\x07");
        }
        clock += 1.0;
        renderer.poll_session(clock);
    };
    let set = |renderer: &mut Renderer, chip: &str| {
        renderer.settings.borrow_mut().set(
            mt_core::Field::Bell,
            &mt_core::Value::Text(String::from(chip)),
        );
        renderer.adopt_all_settings();
    };

    // The shipped row. A `BEL` still wakes the pacer — that is what this build did
    // before the row — and hands the shell nothing.
    assert_eq!(renderer.bell_mode(), BellMode::Off);
    ring(&mut renderer, 1);
    assert_eq!(renderer.take_bell(), None, "`off` handed over a ring");

    set(&mut renderer, "audible");
    assert_eq!(renderer.bell_mode(), BellMode::Audible);
    ring(&mut renderer, 3);
    assert_eq!(
        renderer.take_bell(),
        Some(BellMode::Audible),
        "three rings in one batch did not reach the shell"
    );
    assert_eq!(renderer.take_bell(), None, "one ring was performed twice");

    // Rung under `off`, switched on afterwards: the ring is gone, not queued.
    set(&mut renderer, "off");
    ring(&mut renderer, 1);
    set(&mut renderer, "attention");
    assert_eq!(
        renderer.take_bell(),
        None,
        "a ring the user asked not to hear was handed over by switching the row on"
    );
    ring(&mut renderer, 1);
    assert_eq!(renderer.take_bell(), Some(BellMode::Attention));

    // **Inverted by `R9h-01`.** This block asserted the opposite until the flash
    // existed: `visual` was an unknown chip, read back as `off`, and handed over
    // nothing. The pass is built now, so the same three lines have to say the mode is
    // real — and a `visual` ring still reaches `take_bell`, because `bell_action` is
    // what decides AppKit does nothing with it, not this latch.
    set(&mut renderer, "visual");
    assert_eq!(renderer.bell_mode(), BellMode::Visual);
    ring(&mut renderer, 1);
    assert_eq!(renderer.take_bell(), Some(BellMode::Visual));
}

/// `R9h-01`: the flash reaches the layer it is drawn from, and leaves it again.
///
/// The curve is tested above without a GPU; this is the other half — that a ring under
/// `visual` puts **one** window-sized stroked quad into `self.top`, that its alpha is
/// the ramp's, and that the quad is gone once the flash is over rather than frozen at
/// its last value.
#[test]
fn a_visual_ring_puts_one_stroked_quad_on_the_window_and_takes_it_off_again() {
    use mt_core::settings::BellMode;
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);
    renderer.settings.borrow_mut().set(
        mt_core::Field::Bell,
        &mt_core::Value::Text(String::from("visual")),
    );
    renderer.adopt_all_settings();
    assert_eq!(renderer.bell_mode(), BellMode::Visual);

    // The flash is the only shape in the layer that is a stroke with no fill.
    let band = |renderer: &Renderer| -> Option<ShapeInstance> {
        renderer
            .top
            .shapes
            .iter()
            .find(|shape| shape.stroke_w > 0.0 && shape.fill == 0)
            .copied()
    };

    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(1.0);
    assert!(band(&renderer).is_none(), "a flash with no bell rung");

    renderer.session.as_mut().unwrap().feed_bytes(b"\x07");
    renderer.poll_session(2.0);
    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(2.0);
    let flash = band(&renderer).expect("a `visual` ring drew no flash");
    assert_eq!(
        flash.stroke_col & 0xff,
        (0.55 * 255.0 + 0.5) as u32,
        "the flash did not start at the ramp's peak"
    );
    // Window-sized, inset by half the band: it is the window flashing, not the feed.
    let inset = (BELL_FLASH_BAND_PT * renderer.layout.scale) as f32;
    assert_eq!(flash.size[0], renderer.layout.viewport[0] as f32 - inset);
    assert_eq!(flash.size[1], renderer.layout.viewport[1] as f32 - inset);

    // Half way: dimmer, still there.
    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(2.0 + BELL_FLASH_SECONDS / 2.0);
    let half = band(&renderer).expect("the flash went out early");
    assert!(
        half.stroke_col & 0xff < flash.stroke_col & 0xff,
        "the flash did not dim"
    );

    // Past the end: nothing at all. A quad frozen at its last alpha is the failure
    // this half of the test exists for.
    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(2.0 + BELL_FLASH_SECONDS);
    assert!(band(&renderer).is_none(), "the flash stayed on the window");
}

/// `R9h-01`: the `visual` bell's ramp, read off the instance it is carried in.
///
/// This is the whole reason the curve lives on the CPU. The alpha is a number in a
/// `ShapeInstance`, so the flash's *behaviour* — not merely the fact that something was
/// emitted — is readable here: full strength at the ring, most of the decay spent in
/// the first 80 ms, and nothing at all once it is over.
#[test]
fn the_visual_bells_flash_ramps_down_and_then_stops_existing() {
    // The peak is 0.55 of the accent, and it is a judgement rather than an authored
    // number — the design lists the bell as not in this build at all.
    assert_eq!(bell_flash_alpha(0.0), Some(0.55));
    // A square, not a line: half way through the flash it is already at a quarter
    // strength, which is what makes it read as a flash rather than a slow pulse.
    let half = bell_flash_alpha(BELL_FLASH_SECONDS / 2.0).expect("live at half");
    assert!(
        (half - 0.55 * 0.25).abs() < 1e-9,
        "the tail is not quadratic: {half}"
    );
    assert!(
        half < 0.55 / 2.0,
        "a linear ramp would sit at or above half"
    );
    // Monotone down over the whole life, or it is a pulse and not a decay.
    let mut previous = f64::INFINITY;
    for step in 0..20 {
        let alpha = bell_flash_alpha(BELL_FLASH_SECONDS * f64::from(step) / 20.0)
            .expect("live inside the window");
        assert!(alpha < previous, "the ramp went back up at step {step}");
        previous = alpha;
    }
    // And it ends. Both edges, because the quad is dropped on the answer being `None`
    // and a flash that never ended would sit on the window forever.
    assert_eq!(bell_flash_alpha(BELL_FLASH_SECONDS), None);
    assert_eq!(bell_flash_alpha(BELL_FLASH_SECONDS + 1.0), None);
    assert_eq!(bell_flash_alpha(-0.001), None);
}

/// `window.opacity` reaches the clear the whole window is painted with, premultiplied.
///
/// The two halves the row asked for (`R9e-06`): the value arrives from the file, and
/// what it arrives *at* is the alpha the compositor blends by. `1.0` has to leave the
/// clear byte-identical to the formula that was there before the row existed — that is
/// what makes the refusal in `view.rs`'s `isOpaque` comment a default rather than a
/// rule, and it is why the first assertion is against the raw `srgb_to_linear`.
#[test]
fn the_opacity_row_reaches_the_clear_the_window_is_painted_with() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let bg = renderer.clear_srgb;
    let untouched = [
        srgb_to_linear(bg[0]),
        srgb_to_linear(bg[1]),
        srgb_to_linear(bg[2]),
        1.0,
    ];
    assert_eq!(
        renderer.clear_color_rgba(),
        untouched,
        "the shipped default moved the clear"
    );

    let set = |renderer: &mut Renderer, value: f64| {
        renderer
            .settings
            .borrow_mut()
            .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(value));
        renderer.adopt_all_settings();
    };

    set(&mut renderer, 0.7);
    assert_eq!(renderer.window_opacity(), 0.7);
    let clear = renderer.clear_color_rgba();
    assert!(
        (clear[3] - 0.7).abs() < 1e-12,
        "the alpha did not reach the clear"
    );
    for (channel, raw) in clear[..3].iter().zip(untouched[..3].iter()) {
        assert!(
            (channel - raw * 0.7).abs() < 1e-12,
            "the clear is not premultiplied, so the window composites washed out: \
             {channel} against {raw}"
        );
    }

    // A hand-edited value the row itself cannot produce. An invisible window with the
    // settings screen behind it is not a state a config file may put a user in.
    set(&mut renderer, 0.0);
    let (min, _, _) = mt_core::settings::range(mt_core::Field::WindowOpacity);
    assert_eq!(renderer.window_opacity(), min);

    set(&mut renderer, f64::NAN);
    assert_eq!(
        renderer.window_opacity(),
        1.0,
        "a non-finite opacity must not leave the layer cache permanently unstable"
    );

    set(&mut renderer, 1.0);
    assert_eq!(
        renderer.clear_color_rgba(),
        untouched,
        "back at 100 % the clear is not what it was"
    );
}

#[test]
fn transparent_bars_defaults_on_and_updates_live() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer
        .settings
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
    renderer.adopt_all_settings();
    assert!(renderer.transparent_bars());
    assert_eq!(renderer.chrome_alpha(), 0.7);
    assert!(
        !renderer.unfocused_wash_scales_to_destination_alpha(),
        "the default uniform-alpha pane must retain the original wash pipeline"
    );

    renderer.settings.borrow_mut().set(
        mt_core::Field::TransparentBars,
        &mt_core::Value::Bool(false),
    );
    renderer.adopt_all_settings();
    assert!(!renderer.transparent_bars());
    assert_eq!(renderer.chrome_alpha(), 1.0);
    assert!(
        renderer.unfocused_wash_scales_to_destination_alpha(),
        "an opaque status bar over a translucent body needs per-pixel RGB scaling"
    );
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.pane_focused = false;
    let wash = renderer
        .unfocused_wash(renderer.uniforms().viewport, 0.0)
        .expect("an unfocused pane draws its wash");
    for (channel, got) in wash.color[..3].iter().enumerate() {
        let expected = srgb_to_linear(renderer.clear_srgb[channel]) as f32;
        assert!(
            (*got - expected).abs() < 1e-6,
            "mixed-alpha wash channel {channel} was premultiplied twice: {got} vs {expected}"
        );
    }

    renderer
        .settings
        .borrow_mut()
        .set(mt_core::Field::TransparentBars, &mt_core::Value::Bool(true));
    renderer.adopt_all_settings();
    assert!(renderer.transparent_bars());
    assert_eq!(renderer.chrome_alpha(), 0.7);
}

#[test]
fn classic_bars_use_the_alpha_preserving_shape_prefix_only_when_needed() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    {
        let mut settings = renderer.settings.borrow_mut();
        settings.set(
            mt_core::Field::Theme,
            &mt_core::Value::Text(String::from("metalterm")),
        );
        settings.set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(0.7));
    }
    renderer.adopt_all_settings();
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.rebuild_overlay_layer(0.0);
    let band_shapes = renderer.chrome_bar_shape_count;
    assert!(band_shapes > 0, "classic chrome emitted no band shapes");
    assert_eq!(renderer.translucent_classic_bar_shapes(), band_shapes);

    renderer.settings.borrow_mut().set(
        mt_core::Field::TransparentBars,
        &mt_core::Value::Bool(false),
    );
    renderer.adopt_all_settings();
    assert_eq!(renderer.translucent_classic_bar_shapes(), 0);

    renderer
        .settings
        .borrow_mut()
        .set(mt_core::Field::TransparentBars, &mt_core::Value::Bool(true));
    renderer
        .settings
        .borrow_mut()
        .set(mt_core::Field::WindowOpacity, &mt_core::Value::Float(1.0));
    renderer.adopt_all_settings();
    assert_eq!(
        renderer.translucent_classic_bar_shapes(),
        0,
        "the fully opaque fast path must keep the original single shape draw"
    );
}

/// `window.close_on_exit` reaches the value the pane reads when its child goes.
///
/// Driven through the settings store rather than by calling `apply_setting` with a
/// value, for the reason `the_working_directory_policy_decides_where_a_session_is_started`
/// gives: a test that passes the value in by hand would not notice a field wired to
/// the wrong key. `view.rs`'s
/// `close_on_exit_turns_a_close_into_a_stay_and_leaves_the_diagnosis_alone` is the
/// other half — what the pane does with the answer (`R9e-03`).
#[test]
fn the_close_on_exit_row_reaches_the_value_a_dead_child_is_judged_by() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    assert!(
        renderer.close_on_exit(),
        "the shipped default is what the build did before the row existed"
    );
    for wanted in [false, true, false] {
        renderer.settings.borrow_mut().set(
            mt_core::Field::WindowCloseOnExit,
            &mt_core::Value::Bool(wanted),
        );
        // The path a broadcast from the settings window and a `$EDITOR` reload both
        // take. Nothing else is allowed to be what carries the value.
        renderer.adopt_all_settings();
        assert_eq!(
            renderer.close_on_exit(),
            wanted,
            "`[window] close_on_exit = {wanted}` did not reach the pane"
        );
    }
}

#[test]
fn the_confirm_close_row_reaches_the_close_coordinator_without_file_io() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    use mt_core::settings::ConfirmCloseMode;
    assert_eq!(renderer.confirm_close_mode(), ConfirmCloseMode::Running);
    for (stored, expected) in [
        ("never", ConfirmCloseMode::Never),
        ("always", ConfirmCloseMode::Always),
        ("running", ConfirmCloseMode::Running),
    ] {
        renderer.settings.borrow_mut().set(
            mt_core::Field::WindowConfirmClose,
            &mt_core::Value::Text(String::from(stored)),
        );
        renderer.adopt_all_settings();
        assert_eq!(renderer.confirm_close_mode(), expected);
    }
}

/// `Apply::Regrid` is measured here rather than asserted in `mt-core`: these rows
/// re-lay the grid and hand the child a new window, and no `Live` row does.
///
/// This is `R9e-01`'s witness. The row was filed because `Field::apply()` had no
/// caller anywhere in the workspace, so the enum could say anything; reading the call
/// sites moved `UiZoom` from `Live` to `Regrid`, and this is what makes that reading
/// checkable. `session_grid` is the half that proves the child was told — it moves
/// only through `resize_session`, on the same call whose `notify_child` reaches
/// `Pty::resize` and `TIOCSWINSZ`.
#[test]
fn regrid_rows_move_the_grid_and_no_live_row_does() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);
    let grid = |r: &Renderer| (r.layout.cols, r.layout.rows, r.resize_state().session_grid);

    // A `Live` row first, so the observation has a control: the theme repaints every
    // cell and must not move one of them.
    let before = grid(&renderer);
    renderer.apply_setting(
        mt_core::Field::Theme,
        &mt_core::Value::Text(String::from("smoked-glass")),
    );
    assert_eq!(grid(&renderer), before, "a Live row regridded");

    for (field, value) in [
        (mt_core::Field::FontSize, mt_core::Value::Float(20.0)),
        (mt_core::Field::LineHeight, mt_core::Value::Float(1.0)),
        (mt_core::Field::UiZoom, mt_core::Value::Float(1.3)),
    ] {
        let before = grid(&renderer);
        renderer.apply_setting(field, &value);
        let after = grid(&renderer);
        assert_ne!(
            after, before,
            "{field:?} is Apply::Regrid and moved nothing: {before:?}"
        );
        assert_eq!(
            after.2,
            Some((after.0, after.1)),
            "{field:?} re-laid the grid and left the child on the old window"
        );
        assert_eq!(field.apply(), mt_core::settings::Apply::Regrid);
    }

    // The selected primary face defines the vertical grid metric. A family change must
    // therefore notify the child through the same regrid path as a size change.
    let before = grid(&renderer);
    let current_height = renderer.atlas().font().cell_height();
    let target = mt_atlas::font::installed_monospace_families()
        .into_iter()
        .find(|family| {
            mt_atlas::FontSet::with_family(
                family,
                renderer.atlas().font().size(),
                renderer.atlas().font().scale(),
            )
            .is_ok_and(|set| (set.primary().cell_height() - current_height).abs() > f64::EPSILON)
        });
    let Some(target) = target else {
        eprintln!("no second monospace family with different row metrics; skipping family regrid");
        return;
    };
    renderer.apply_setting(
        mt_core::Field::FontFamily,
        &mt_core::Value::Text(target.clone()),
    );
    let after = grid(&renderer);
    assert_eq!(
        after.2,
        Some((after.0, after.1)),
        "FontFamily re-laid the grid and left the child on the old window"
    );
    assert_eq!(
        mt_core::Field::FontFamily.apply(),
        mt_core::settings::Apply::Regrid
    );
    assert_ne!(
        after, before,
        "{target} has different row metrics but did not change the grid"
    );
    assert_eq!(
        renderer.atlas().font().line_height(),
        1.0,
        "changing the font family discarded the selected line height"
    );
}

#[test]
fn a_pixel_identical_line_height_step_reuses_the_current_atlas() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 1.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.set_font_size(10.0);

    let pair = {
        let atlas = renderer.atlas();
        let font = atlas.font();
        let stops: Vec<f64> = (0..=8).map(|i| 1.0 + f64::from(i) * 0.05).collect();
        stops.windows(2).find_map(|pair| {
            (font.cell_height_for_line_height(pair[0]) == font.cell_height_for_line_height(pair[1]))
                .then_some((pair[0], pair[1]))
        })
    };
    let Some((first, second)) = pair else {
        eprintln!("this face has no pixel-identical adjacent stops at 10pt @1x; skipping");
        return;
    };

    renderer.set_line_height(first);
    let atlas_before = std::rc::Rc::clone(&renderer.atlas_handle.atlas);
    let count_before = ctx.atlas_count();
    renderer.set_line_height(second);

    assert!(std::rc::Rc::ptr_eq(
        &atlas_before,
        &renderer.atlas_handle.atlas
    ));
    assert_eq!(ctx.atlas_count(), count_before);
    assert_eq!(renderer.line_height, second);
}

#[test]
fn the_last_renderer_to_regrid_releases_the_obsolete_atlas() {
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut first) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let Ok(mut second) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no second renderer; skipping");
        return;
    };
    assert_eq!(ctx.atlas_count(), 1, "the initial renderers did not share");

    first.set_line_height(1.0);
    assert_eq!(
        ctx.atlas_count(),
        2,
        "the atlas still used by the second renderer was released"
    );
    second.set_line_height(1.0);
    assert_eq!(
        ctx.atlas_count(),
        1,
        "the obsolete 1.2× atlas remained resident after the last renderer left it"
    );
    assert!(std::rc::Rc::ptr_eq(
        &first.atlas_handle.atlas,
        &second.atlas_handle.atlas
    ));
}

#[test]
fn drawable_paths_do_not_prepare_a_half_drawn_synchronized_frame() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);

    // Model a TUI redraw split across pty reads: erase first, replacement later.
    // `setFrameSize:` used to prepare and present the first half directly while the
    // display-link path correctly held it.
    renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[?2026h\x1b[2Jold frame erased");
    renderer.poll_session(1.0);
    assert_eq!(
        renderer.pacer.cadence(1.0),
        crate::cadence::Cadence::Held,
        "the parser did not open the synchronized-output gate"
    );
    assert!(
        renderer.prepare_frame(1.0, 0.0).is_none(),
        "a drawable path prepared the erase half of a TUI redraw"
    );

    renderer
        .session
        .as_mut()
        .unwrap()
        .feed_bytes(b"\x1b[Hnew complete frame\x1b[?2026l");
    renderer.poll_session(1.01);
    assert!(
        renderer.prepare_frame(1.01, 0.0).is_some(),
        "closing synchronized output did not release the complete frame"
    );
}

/// The last bounded drag step already owns the final geometry. Mouse-up reports those
/// same columns again, so the model's same-grid fast path must not manufacture an
/// identity settle or leave anything for the renderer to animate.
#[test]
fn a_real_drag_leaves_the_settle_nothing_to_travel() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);
    // Enough long lines that every bounded step rewraps, and the unbounded pass has
    // history above the bounded window left to do.
    let body = "=".repeat(usize::from(renderer.layout.cols) * 3 / 4);
    let mut setup = String::new();
    for line in 0..200 {
        setup.push_str(&format!("line {line} {body}\r\n"));
    }
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(setup.as_bytes(), 0);

    renderer.set_live_resizing(true);
    for step in 0..10 {
        renderer.resize(1200.0 - f64::from(step) * 60.0, 700.0, 2.0);
    }

    // The unbounded pass mouse-up requests is a same-grid report. It must remain the
    // allocation-free no-op rather than manufacturing an identity settle table.
    let size = renderer.win_size();
    let session = renderer.session.as_mut().unwrap();
    assert!(
        session.scrollback_len() > usize::from(size.rows) * 2,
        "the setup left no history above the bounded window"
    );
    session.resize_model(size, false, mt_core::ViewAnchor::LiveBottom);
    assert!(
        session.take_settle().is_none(),
        "the same-grid unbounded pass manufactured an identity settle"
    );

    // Mouse-up. AppKit sends the size the drag already ended on.
    renderer.set_live_resizing(false);
    renderer.resize(1200.0 - 9.0 * 60.0, 700.0, 2.0);
    assert!(
        renderer.settle_start.is_none(),
        "a mouse-up with nothing to travel armed a settle"
    );
}

/// The rewrap recomputes `view_offset` itself, so the line being read
/// keeps its place across a resize. The animator is the authority on where the
/// viewport is and it is not part of that conversation: left holding its pre-resize
/// position it writes that back on the next gesture, and the view jumps to whatever
/// happens to sit that many lines above the new bottom.
#[test]
fn a_resize_while_scrolled_back_keeps_the_scroll_animator_in_sync() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // Advanced directly rather than through the pty, the same reason the dock tests
    // below do: the subject is the rewrap, and a real command would add a wait and a
    // flake without adding coverage. The lines are long enough that halving the
    // window splits every one of them, which is what moves the anchor.
    let body = "=".repeat(usize::from(renderer.layout.cols) * 3 / 4);
    let mut setup = String::new();
    for line in 0..200 {
        setup.push_str(&format!("line {line} {body}\r\n"));
    }
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    const BACK: f64 = 20.0;
    assert!(
        renderer.scrollback_lines() > BACK,
        "the setup produced no history to scroll into"
    );
    renderer.scroll_drag(BACK, 0.0);
    let before = renderer.session.as_ref().expect("no session").view_offset();
    assert_eq!(before, BACK as usize, "the drag never reached history");

    renderer.resize(600.0, 700.0, 2.0);

    let after = renderer.session.as_ref().expect("no session").view_offset();
    assert_ne!(
        after, before,
        "the rewrap left the offset where it was, so this proves nothing"
    );
    assert_eq!(
        renderer.scroll.target(),
        after as f64,
        "the animator kept its pre-resize target: animator={} screen={after}, before={before}",
        renderer.scroll.target()
    );
    // `placement` reads `current`, and that is the field the next frame pushes back
    // into the model — a synced `target` on its own would still snap.
    assert_eq!(
        renderer.scroll.placement(renderer.layout.cell_h).lines,
        after,
        "the next frame would write a stale position back over the rewrap's"
    );

    // The other half of the contract: a trackpad leaves a fractional position, which
    // `placement` hands to the model as the line *above* it. That is agreement, not
    // drift, and the sync must not snap the remainder away — it is the sub-line
    // fidelity the whole scroll path exists for.
    renderer.scroll_drag(0.4, 0.0);
    let fractional = renderer.scroll.position();
    assert!(fractional.fract() > 0.0, "the drag left nothing fractional");
    renderer.sync_scroll_to_view();
    assert_eq!(
        renderer.scroll.position(),
        fractional,
        "the sync ate a legitimate sub-line remainder"
    );
}

#[test]
fn sparse_fill_and_alternate_screen_cycles_do_not_accumulate_viewport_offset() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let mut setup = String::new();
    for line in 0..200 {
        setup.push_str(&format!("line-{line}\r\n"));
    }
    // Leave only three live rows occupied without erasing row zero. History remains
    // contiguous, so the sparse-feed anchor fills the resulting gap from it.
    setup.push_str("\x1b[3;1H\x1b[J");
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();
    assert!(
        renderer.secondary_click_action() == SecondaryClickAction::OpenNativeMenu,
        "the primary-screen shell did not expose its native context menu"
    );
    let fill = renderer.anchor_gap().1;
    assert!(fill > 0, "the setup produced no sparse history fill");

    renderer.scroll_drag(7.4, 0.0);
    let fractional = renderer.scroll.position().fract();
    let model_offset = renderer.session.as_ref().unwrap().view_offset();
    assert_eq!(
        model_offset,
        renderer.scroll.placement(renderer.layout.cell_h).lines + fill
    );
    renderer.sync_scroll_to_view();
    assert_eq!(
        renderer.session.as_ref().unwrap().view_offset(),
        model_offset
    );
    assert!(
        (renderer.scroll.position().fract() - fractional).abs() < 1e-9,
        "sync double-counted sparse fill or discarded the sub-line remainder"
    );

    for cycle in 0..12 {
        renderer
            .session
            .as_mut()
            .unwrap()
            .feed_bytes(b"\x1b[?1049h");
        renderer.poll_session(1.0 + f64::from(cycle) * 0.1);
        assert!(renderer.alt_screen());
        assert!(
            renderer.secondary_click_action() == SecondaryClickAction::Ignore,
            "an alternate-screen TUI exposed the native context menu"
        );
        assert!(
            renderer.scroll.is_at_bottom(),
            "primary scroll leaked into alt"
        );
        assert_eq!(
            renderer.layout.chrome_bottom, 0.0,
            "alt kept primary bottom chrome"
        );

        renderer
            .session
            .as_mut()
            .unwrap()
            .feed_bytes(b"\x1b[?1049l");
        renderer.poll_session(1.05 + f64::from(cycle) * 0.1);
        assert!(!renderer.alt_screen());
        assert!(
            renderer.secondary_click_action() == SecondaryClickAction::OpenNativeMenu,
            "leaving the TUI did not restore the native context menu"
        );
        assert!(
            (renderer.scroll.position().fract() - fractional).abs() < 1e-9,
            "alternate-screen cycle {cycle} accumulated fractional drift"
        );
        let expected =
            renderer.scroll.placement(renderer.layout.cell_h).lines + renderer.anchor_gap().1;
        assert_eq!(
            renderer.session.as_ref().unwrap().view_offset(),
            expected,
            "alternate-screen cycle {cycle} left model and animator desynchronised"
        );
    }
}

/// The wiring, not the helper: `resize` is not the only path that reflows.
///
/// Mouse-up does not always arrive with another resize event. The final bounded drag
/// step now completes the visible anchor, so the same-grid unbounded pass is a no-op;
/// a font-size step still reflows from another place. Both leave model and animator
/// on the same offset.
#[test]
fn the_other_reflow_paths_keep_the_scroll_animator_in_sync() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_clock(0.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let body = "=".repeat(usize::from(renderer.layout.cols) * 3 / 4);
    let mut setup = String::new();
    for line in 0..200 {
        setup.push_str(&format!("line {line} {body}\r\n"));
    }
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    // Deep enough to exercise the bounded anchor rather than the live-bottom shortcut.
    let back = renderer.scrollback_lines() - 8.0;
    assert!(back > 0.0, "the setup produced no history to scroll into");
    renderer.scroll_drag(back, 0.0);

    // A drag, then mouse-up at the size the drag ended on. The bounded step has already
    // moved the anchor; the repeated geometry must not move it a second time.
    renderer.set_live_resizing(true);
    renderer.resize(600.0, 700.0, 2.0);
    let before = renderer.session.as_ref().expect("no session").view_offset();
    renderer.set_live_resizing(false);
    let after = renderer.session.as_ref().expect("no session").view_offset();
    assert_eq!(
        after, before,
        "the same-grid mouse-up repeated the completed bounded reflow"
    );
    assert_eq!(
        renderer.scroll.placement(renderer.layout.cell_h).lines,
        after,
        "the mouse-up rewrap left the animator behind"
    );
    renderer.rebuild_grid();
    assert_eq!(
        renderer.session.as_ref().expect("no session").view_offset(),
        after,
        "the next frame repeated the already-flushed mouse-up reflow"
    );

    // And the same again through a font-size step, which reflows from a third place.
    let before = renderer.session.as_ref().expect("no session").view_offset();
    renderer.set_font_size(18.0);
    let after = renderer.session.as_ref().expect("no session").view_offset();
    assert_ne!(after, before, "the font change moved nothing");
    assert_eq!(
        renderer.scroll.placement(renderer.layout.cell_h).lines,
        after,
        "the font change left the animator behind"
    );
}

/// The whole grid changing position is exactly the class of motion
/// Reduce Motion exists to switch off.
#[test]
fn reduce_motion_settles_the_rewrap_instantly() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);
    renderer.motion_enabled = false;
    renderer.resize(600.0, 700.0, 2.0);
    assert!(renderer.settle_start.is_none());
}

/// The settle branch used to `collect()` a fresh `Vec<f32>` on every
/// `build_row_infos_into` call during the ~420 ms settle window. It should instead
/// reuse `settle_ys_scratch`, the same `take`/`clear`/refill idiom
/// `changed_rows_scratch` and `deletions_scratch` already use in this file.
///
/// A plain before/after `capacity()` comparison would not catch a regression back to
/// `collect()`: a fresh Vec sized to the same row count reports the same capacity
/// number every call. Seeding the scratch field with a capacity no row count would
/// ever reach, and asserting it survives two rebuilds, only holds if the field is the
/// actual buffer being written into — not a same-sized stand-in allocated beside it.
#[test]
fn settle_row_rebuild_does_not_grow_the_scratch_buffer_across_calls() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    // Arms the settle branch directly — the scratch buffer's reuse behaviour does not
    // depend on how the settle started, only on `settle_start` being armed.
    renderer.settle_start = Some(0.0);

    const SEEDED_CAPACITY: usize = 100_000;
    renderer.settle_ys_scratch = Vec::with_capacity(SEEDED_CAPACITY);

    let mut rows = Vec::new();
    renderer.build_row_infos_into(&mut rows);
    assert!(!rows.is_empty(), "resize produced no rows to settle");
    assert_eq!(
        renderer.settle_ys_scratch.len(),
        rows.len(),
        "the scratch field was not actually written — is it still read from?"
    );
    assert!(
        renderer.settle_ys_scratch.capacity() >= SEEDED_CAPACITY,
        "the seeded buffer was replaced rather than reused"
    );

    renderer.build_row_infos_into(&mut rows);
    assert_eq!(renderer.settle_ys_scratch.len(), rows.len());
    assert!(
        renderer.settle_ys_scratch.capacity() >= SEEDED_CAPACITY,
        "capacity must not keep growing (or shrink via reallocation) call to call"
    );
}

/// The model follows every live grid, but a primary-screen child sees only the
/// settled geometry. Its transcript is locally reflowable; the ED 3 regression test
/// separately guarantees a final authoritative redraw cannot leave stale copies.
#[test]
fn a_primary_live_drag_coalesces_child_notifications_until_mouse_up() {
    assert!(
        should_resize_pty(true, false, true),
        "local grid is out of date"
    );
    assert!(
        !should_resize_pty(true, true, false),
        "pending child notification must not repeat a same-grid live reflow"
    );
    assert!(
        should_resize_pty(false, true, false),
        "mouse-up unbounded pass"
    );
    assert!(should_resize_pty(false, true, true));

    // The one case that sends nothing: `setFrameSize:` arrives far more often than
    // the column count moves, and each of these is an ioctl and a prompt redraw.
    assert!(
        !should_resize_pty(false, false, false),
        "nothing changed shape"
    );

    assert!(
        !should_notify_child(true, false, true, false),
        "an intermediate live grid must not signal the child"
    );
    assert!(
        should_notify_child(false, true, false, false),
        "mouse-up must flush the final geometry"
    );
    assert!(
        should_notify_child(false, false, true, false),
        "a discrete resize must reach the child"
    );
}

#[test]
fn an_alternate_screen_tui_tracks_each_distinct_live_grid() {
    assert!(
        should_notify_child(true, false, true, true),
        "the TUI kept drawing old coordinates into the resized local grid"
    );
    assert!(
        !should_notify_child(true, true, false, true),
        "a duplicate pixel callback at the same grid sent a redundant SIGWINCH"
    );
    assert!(
        should_notify_child(false, true, false, true),
        "mouse-up must still settle the final unbounded primary reflow"
    );
}
