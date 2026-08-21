#![cfg(test)]

use super::*;

#[test]
fn the_submitted_executable_is_the_command_word_alone() {
    for (command, executable) in [
        ("codex", Some("codex")),
        ("claude --model opus", Some("claude")),
        ("/Users/alex/.local/bin/claude", Some("claude")),
        ("command codex --resume", Some("codex")),
        ("exec claude", Some("claude")),
        ("DEBUG=1 codex", Some("codex")),
        ("'quoted-agent' --flag", Some("quoted-agent")),
        ("git status", Some("git")),
        ("echo claude", Some("echo")),
        ("", None),
        ("   ", None),
        ("DEBUG=1", None),
    ] {
        assert_eq!(submitted_executable(command), executable, "parsing: {command:?}");
    }
}

/// The learned set starts empty — no name ships in the code — and forgets on demand,
/// which is what makes a wrong entry cost one command instead of every one after it.
#[test]
fn only_observed_agents_release_the_dock_predictively() {
    assert!(!agent_is_learned("mt-test-never-seen"));
    learn_agent("mt-test-learned");
    assert!(agent_is_learned("mt-test-learned"));
    unlearn_agent("mt-test-learned");
    assert!(!agent_is_learned("mt-test-learned"));
}

#[test]
fn an_agent_handoff_lasts_until_the_next_dock_prompt() {
    let mut handoff = InlineAgentDock::Submitted;
    handoff.observe(SemanticPhase::Input, false, true);
    assert_eq!(handoff, InlineAgentDock::Submitted);
    handoff.observe(SemanticPhase::Output, true, false);
    assert_eq!(handoff, InlineAgentDock::Active);
    handoff.observe(SemanticPhase::Input, false, true);
    assert_eq!(handoff, InlineAgentDock::Held);

    let mut fast = InlineAgentDock::Submitted;
    fast.observe(SemanticPhase::Input, true, true);
    assert_eq!(fast, InlineAgentDock::Held);
}

/// The gutter is drawn 4 pt from the window edge, which is inside column zero once
/// the padding has stood down — and it has nothing to mark on a canvas it does not
/// own. Masked, not unset: the user's own chip comes back when the program exits.
#[test]
fn the_alternate_screen_masks_the_gutter_without_touching_the_setting() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // Set explicitly rather than trusting the defaults: `Renderer::new` loads the
    // real settings file, and a developer with passes switched off would otherwise
    // see this test pass without ever exercising the mask.
    renderer.motion_enabled = true;
    renderer.flags_mask = fx::ALL;
    assert_ne!(
        renderer.uniforms().flags_mask & fx::BLOCKS,
        0,
        "the gutter is on off the alternate screen"
    );

    renderer.layout.chrome = Chrome {
        dock: false,
        alt: true,
    };
    assert_eq!(
        renderer.uniforms().flags_mask & fx::BLOCKS,
        0,
        "the gutter must not overprint column zero"
    );
    assert_ne!(
        renderer.flags_mask & fx::BLOCKS,
        0,
        "the user's own settings.fx.blocks chip must survive"
    );
}

#[test]
fn ime_preedit_is_a_reversible_visual_overlay() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.rebuild_overlay_layer(0.0);
    let baseline = renderer.top.glyphs.len();

    renderer.set_preedit("かな", 1.0);
    renderer.rebuild_overlay_layer(1.0);
    assert!(renderer.top.glyphs.len() > baseline, "preedit drew no visible glyphs");
    assert!(!renderer.preedit.is_empty());

    renderer.set_preedit("", 2.0);
    renderer.rebuild_overlay_layer(2.0);
    assert_eq!(renderer.top.glyphs.len(), baseline, "clearing preedit left stale glyphs");
}

/// Every stop `UI scale` offers has to move the terminal's chrome.
///
/// `set_ui_scale` used to snap to a private list of four — the chips the row was once
/// drawn as. When the row became a stepper over tenths, `1.1` and `1.2` both landed on
/// `1.15`: the settings window resized and the terminal behind it did not, so two
/// surfaces meant to scale together drifted apart at exactly those two stops.
#[test]
fn every_stop_the_settings_row_offers_reaches_the_chrome() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1600.0, 1000.0, 2.0);

    let (min, max, step) = mt_core::settings::range(mt_core::Field::UiZoom);
    let mut stop = min;
    let mut seen: Vec<(f64, f64)> = Vec::new();
    while stop <= max + step / 2.0 {
        renderer.set_ui_scale(stop);
        assert!(
            (renderer.ui_zoom - stop).abs() < 1e-9,
            "{stop} was quantised to {}",
            renderer.ui_zoom
        );
        seen.push((stop, renderer.layout.chrome_top));
        stop += step;
    }

    // And each one is a different chrome, not merely a different number held.
    for pair in seen.windows(2) {
        let [(a, top_a), (b, top_b)] = pair else {
            continue;
        };
        assert!(
            top_b > top_a,
            "{a} and {b} draw the same chrome ({top_a} pt)"
        );
    }
}

/// The old `sync_dock_band` recovered the reserved state by measuring `chrome_bottom`
/// back out. Two independent axes leave no signature one distance can carry, so the
/// contract is now an equality against the mode the layout was built with.
#[test]
fn sync_chrome_rebuilds_until_the_layout_matches_what_the_session_wants() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // `Renderer::new` builds a 1x1 placeholder layout, so give it a real window
    // first — otherwise every row count below is clamped to one.
    renderer.resize(1600.0, 1000.0, 2.0);
    // No session attached, so nothing owns the input and nothing owns the screen.
    assert_eq!(
        renderer.chrome_wanted(),
        Chrome::PLAIN,
        "a renderer with no session wants neither band"
    );
    // Put it in the state a live session starts in, which is not what it wants.
    let session_layout = {
        let atlas = renderer.atlas();
        GridLayout::session(&atlas, 1600.0, 1000.0, Chrome::SESSION, renderer.ui_zoom)
    };
    renderer.layout = session_layout;
    let before = renderer.layout.rows;

    renderer.sync_chrome();

    assert_eq!(
        renderer.layout.chrome,
        renderer.chrome_wanted(),
        "sync_chrome left the layout disagreeing with the session"
    );
    assert!(
        renderer.layout.rows > before,
        "releasing the dock's band must add rows"
    );

    // Already in sync: the second call must be a no-op rather than a second regrid.
    let rows = renderer.layout.rows;
    renderer.sync_chrome();
    assert_eq!(renderer.layout.rows, rows);
}

/// The whole handoff against a real shell: an ordinary command keeps the
/// reservation, the first run of a raw-input program releases it reactively and
/// teaches its name, the second run of that name releases before Return reaches the
/// shell, and a prediction that observation refutes is unlearned. The fake agent's
/// name is deliberately one no list could have shipped.
#[test]
fn submitting_a_command_reclaims_the_dock_before_the_child_starts() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1600.0, 1000.0, 2.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    if !session.expects_edit_line() {
        eprintln!("the configured shell has no dock; skipping");
        return;
    }
    renderer.session = Some(session);
    renderer.sync_chrome();
    assert!(renderer.layout.chrome.dock, "the setup never reserved the dock");
    let reserved_rows = renderer.layout.rows;

    fn pump_until(
        renderer: &mut Renderer,
        mut done: impl FnMut(&mut Renderer) -> bool,
    ) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            renderer.poll_session(0.0);
            if done(renderer) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }
    fn type_command(renderer: &mut Renderer, command: &str) {
        assert!(renderer.send_input(command.as_bytes(), 0.0, false));
        assert!(
            pump_until(renderer, |r| {
                r.session
                    .as_ref()
                    .is_some_and(|session| dock_command(session).0 == command)
            }),
            "the shell never echoed {command:?} into its edit line"
        );
    }

    // Install local functions under names no shipped list could contain: one that
    // behaves like an inline agent (raw input on the primary screen) and one that is
    // an ordinary canonical command wearing a learned name. `sleep 1` keeps the
    // definition line itself an ordinary command — the control group for "plain
    // output must not regrid".
    let definition = "sleep 1; mt_fake_agent(){ stty -icanon -echo; sleep 30; }; \
                      mt_fake_tool(){ sleep 2; }";
    if !pump_until(&mut renderer, |r| r.dock_is_input()) {
        eprintln!("the shell never reported its edit line; skipping");
        return;
    }
    assert!(renderer.send_input(definition.as_bytes(), 0.0, false));
    assert!(pump_until(&mut renderer, |r| {
        r.session
            .as_ref()
            .is_some_and(|session| !dock_command(session).0.is_empty())
    }));
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(renderer.layout.chrome.dock, "an ordinary command released the dock");
    assert_eq!(renderer.layout.rows, reserved_rows);

    let mut saw_output = false;
    assert!(
        pump_until(&mut renderer, |r| {
            saw_output |= r.session.as_ref().unwrap().semantic_phase() == SemanticPhase::Output;
            saw_output && r.dock_is_input()
        }),
        "the setup command never ran"
    );
    assert!(renderer.layout.chrome.dock, "plain output released the dock");
    assert_eq!(renderer.layout.rows, reserved_rows);

    // First launch of an unknown raw-input program: nothing is predicted at Return —
    // no name ships — but observation must release the band within a few pumps and
    // teach the name it was launched under.
    assert!(!agent_is_learned("mt_fake_agent"));
    type_command(&mut renderer, "mt_fake_agent");
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(renderer.layout.chrome.dock, "an unknown name was predicted");
    assert!(
        pump_until(&mut renderer, |r| !r.layout.chrome.dock),
        "a raw-input program never released the dock reactively"
    );
    assert!(renderer.layout.rows > reserved_rows);
    assert!(agent_is_learned("mt_fake_agent"), "the confirmed name was not learned");

    // Interrupt it: the band returns at the prompt, and the name survives — this
    // handoff was confirmed, not refuted.
    assert!(renderer.send_input(b"\x03", 0.0, false));
    assert!(
        pump_until(&mut renderer, |r| r.dock_is_input() && r.layout.chrome.dock),
        "the dock never came back after the agent exited"
    );
    assert_eq!(renderer.layout.rows, reserved_rows);
    assert!(agent_is_learned("mt_fake_agent"));

    // Second launch: the learned name releases before Return reaches the shell, so
    // the child is born at its final geometry and never resized after it starts.
    type_command(&mut renderer, "mt_fake_agent");
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(
        !renderer.layout.chrome.dock,
        "Return reached the shell before the dock rows were reclaimed"
    );
    assert!(renderer.layout.rows > reserved_rows);
    let child_rows = renderer.layout.rows;
    assert!(pump_until(&mut renderer, |r| {
        r.session.as_ref().unwrap().semantic_phase() == SemanticPhase::Output
    }));
    assert_eq!(
        renderer.layout.rows, child_rows,
        "the child was resized again after it started"
    );
    assert!(renderer.send_input(b"\x03", 0.0, false));
    assert!(
        pump_until(&mut renderer, |r| r.dock_is_input() && r.layout.chrome.dock),
        "the dock never came back after the second run"
    );

    // A wrong prediction heals itself: a learned name that runs an ordinary
    // canonical command mispredicts once and is unlearned when the band returns.
    learn_agent("mt_fake_tool");
    type_command(&mut renderer, "mt_fake_tool");
    assert!(renderer.send_input(b"\r", 0.0, false));
    assert!(!renderer.layout.chrome.dock, "a learned name was not predicted");
    assert!(
        pump_until(&mut renderer, |r| r.dock_is_input() && r.layout.chrome.dock),
        "the dock never returned after the mispredicted command"
    );
    assert_eq!(renderer.layout.rows, reserved_rows);
    assert!(!agent_is_learned("mt_fake_tool"), "a refuted prediction stayed learned");
}

/// DECSET 1049 is the signal, and it is the only one that retires the padding.
#[test]
fn entering_the_alternate_screen_is_what_retires_the_padding() {
    let a = mt_atlas::Atlas::new(
        mt_atlas::FontSet::new(15.0, 2.0).expect("no usable monospace font"),
    );
    // dock_owns_input now takes &Session, so the term needs a real Session around it;
    // advanced directly rather than through the pty for the same reason every other
    // OSC-injection test in this file is: deterministic, no dependency on the shell.
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 24,
        width_px: 640,
        height_px: 384,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(b"\x1b[?1049h", 1000);
    assert!(
        session.is_alternate_screen(),
        "1049h did not reach the term"
    );
    let alt = crate::grid::GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: dock_owns_input(&session, SemanticPhase::Output),
            alt: session.is_alternate_screen(),
        },
        1.0,
    );
    let idle = crate::grid::GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
    assert!(
        alt.cols > idle.cols,
        "the program did not get the padding back"
    );
    assert!(alt.pad_x < alt.cell_w);

    session.term_mut().advance(b"\x1b[?1049l", 1000);
    assert!(
        !session.is_alternate_screen(),
        "1049l did not restore the primary screen"
    );
    // And the geometry comes back exactly. Compared against a dockless layout rather
    // than `idle`, so the dock axis cannot stand in for the padding axis here.
    let back = crate::grid::GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: dock_owns_input(&session, SemanticPhase::Output),
            alt: session.is_alternate_screen(),
        },
        1.0,
    );
    let plain = crate::grid::GridLayout::session(&a, 1600.0, 1000.0, Chrome::PLAIN, 1.0);
    assert_eq!(
        (back.cols, back.rows, back.pad_x),
        (plain.cols, plain.rows, plain.pad_x),
        "leaving the alternate screen must restore the geometry exactly"
    );
}

/// The regression the whole design exists to prevent. `dock_owns_input` is false in
/// three situations and only one of them is the alternate screen; keying the padding
/// on it would make the window breathe on every command.
///
/// A guard, not a red step: it holds before the alt branch exists and after. Its job
/// is to fail on a *later* edit that re-keys padding onto the dock flag.
#[test]
fn ordinary_output_stands_the_dock_down_but_not_the_padding() {
    let a = mt_atlas::Atlas::new(
        mt_atlas::FontSet::new(15.0, 2.0).expect("no usable monospace font"),
    );
    let Ok(running) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 24,
        width_px: 640,
        height_px: 384,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    assert!(
        !dock_owns_input(&running, SemanticPhase::Output),
        "a command is running: the dock has no caret to draw"
    );
    assert!(
        !running.is_alternate_screen(),
        "and yet no program owns the screen"
    );

    let idle = crate::grid::GridLayout::session(&a, 1600.0, 1000.0, Chrome::SESSION, 1.0);
    let output = crate::grid::GridLayout::session(
        &a,
        1600.0,
        1000.0,
        Chrome {
            dock: dock_owns_input(&running, SemanticPhase::Output),
            alt: running.is_alternate_screen(),
        },
        1.0,
    );
    assert_eq!(
        output.pad_x, idle.pad_x,
        "output must not move the window padding"
    );
    assert_eq!(output.cols, idle.cols, "nor the column count");
    assert!(
        output.rows > idle.rows,
        "but the dock's band does come back as rows"
    );
}

#[test]
fn feed_scissor_rounds_inward_and_never_reaches_chrome() {
    let rect = vertical_scissor([1000.0, 601.0], 96.25, 503.75);
    assert_eq!(rect.x, 0);
    assert_eq!(rect.y, 97);
    assert_eq!(rect.width, 1000);
    assert_eq!(rect.height, 406);
}

#[test]
fn an_idle_poll_does_not_erase_a_sparse_new_line_event() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.new_rows = (3, 120);

    // This is the poll immediately after a sparse line arrived: no session/new
    // high-water mark is available, but the GPU still owes the event visible frames.
    renderer.note_arrived_rows(None);

    assert_eq!(renderer.new_rows, (3, 120));
}

#[test]
fn a_commit_at_wrapping_timestamp_zero_is_still_active() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.commit_active = true;
    renderer.commit_ms = 0;
    renderer.commit_block = 7;
    let uniforms = renderer.uniforms();
    assert_eq!(uniforms.commit_variant, renderer.motion.commit.code());
    assert_eq!(uniforms.commit_ms, 0);
    assert_eq!(uniforms.commit_block, 7);
}

#[test]
fn active_and_parked_cursors_use_blueprint_theme_roles() {
    let theme = default_theme();
    assert_eq!(cursor_colour(&theme, false), theme.accent);
    assert_eq!(cursor_colour(&theme, true), theme.d3());
}

/// A split draws one caret per pane, and the panes nobody is typing into have to say
/// so: parked colour, and no blink.
///
/// The half that matters as much as the feature is the default. A window that was
/// never split never calls the setter, so it must be indistinguishable from the code
/// before the setter existed — asserted here rather than assumed, because it is the
/// state every single-pane window in the world is in.
#[test]
fn an_unfocused_pane_parks_its_caret_and_a_lone_pane_never_notices() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    assert!(
        renderer.pane_focused,
        "a renderer nobody has told anything must own its caret"
    );
    assert!(!renderer.caret_is_parked(), "and draw it active");
    assert!(
        !renderer.set_pane_focused(true, 0.0),
        "being told what it already knew must not buy a frame"
    );

    assert!(
        renderer.set_pane_focused(false, 0.0),
        "losing focus is news, and the frame that shows it has to be asked for"
    );
    assert!(renderer.caret_is_parked(), "the caret is still the accent");
    assert_eq!(
        cursor_colour(&renderer.theme, renderer.caret_is_parked()),
        renderer.theme.d3(),
        "an unfocused pane drew the accent caret of the pane being typed into"
    );
    assert!(
        !renderer.set_pane_focused(false, 1.0),
        "a repeated answer must not wake the pacer again"
    );
    assert!(
        renderer.set_pane_focused(true, 1.0),
        "and focus coming back is news too"
    );
    assert_eq!(
        cursor_colour(&renderer.theme, renderer.caret_is_parked()),
        renderer.theme.accent
    );
}

/// The other half of the same cue: the pane that is not being typed into wears a
/// wash of its own background, and the focused one encodes nothing at all.
///
/// The assertion that matters is the colour, not the presence. The wash is mixed
/// into a drawable whose background is already premultiplied by `window_opacity`, so
/// the fill has to be too — a fill built from the raw theme colour would *lighten* a
/// translucent window's unfocused pane instead of muting it, and would still look
/// right in every opaque screenshot. `clear_color_rgba` is where that premultiply
/// lives for the flat path, so the two are compared directly.
#[test]
fn an_unfocused_pane_washes_itself_in_its_own_background() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let viewport = renderer.uniforms().viewport;
    assert!(
        renderer.unfocused_wash(viewport, 0.0).is_none(),
        "the pane holding the keyboard encoded a wash over itself"
    );

    for opacity in [1.0, 0.8] {
        renderer.window_opacity = opacity;
        renderer.pane_focused = false;
        // Flipped by hand, so `focus_fade_start` stays `None` and the wash is read
        // at the depth it settles to rather than partway into a fade.
        let wash = renderer
            .unfocused_wash(viewport, 0.0)
            .expect("an unfocused pane draws the wash");
        assert_eq!(wash.origin, [0.0, 0.0]);
        assert_eq!(wash.size, viewport, "the wash has to cover the whole pane");
        assert_eq!(
            wash.color[3], UNFOCUSED_WASH,
            "the wash's own alpha is the mix, not the window's"
        );
        let clear = renderer.clear_color_rgba();
        for i in 0..3 {
            assert!(
                (wash.color[i] as f64 - clear[i]).abs() < 1e-6,
                "at opacity {opacity} channel {i} washed toward {} and the drawable \
                 already holds {}",
                wash.color[i],
                clear[i]
            );
        }
    }
}

/// The wash travels rather than snapping, and it stops costing anything the moment
/// it arrives.
///
/// Three properties, and the third is the one that makes the fade affordable: a pane
/// that has finished fading *back* to focus encodes nothing at all again, so the
/// steady state of every window in the world is untouched by the animation existing.
#[test]
fn the_wash_fades_between_the_two_depths_and_then_costs_nothing() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let viewport = renderer.uniforms().viewport;

    assert!(renderer.set_pane_focused(false, 1.0));
    assert!(
        renderer.wash_alpha(1.0) < 0.01,
        "the wash was already there on the frame focus left: {}",
        renderer.wash_alpha(1.0)
    );
    let middle = renderer.wash_alpha(1.0 + FOCUS_FADE_SECONDS / 2.0);
    assert!(
        middle > 0.0 && middle < UNFOCUSED_WASH,
        "half way through the fade the wash was at {middle}, not between the depths"
    );
    assert_eq!(
        renderer.wash_alpha(1.0 + FOCUS_FADE_SECONDS),
        UNFOCUSED_WASH,
        "the fade did not arrive at the full depth"
    );
    // The frames it needs. This asserts the outcome and not the route to it: with
    // `IDLE_AFTER` at 400 ms the pane would stay Active through a 200 ms fade on
    // `wake_once` alone, so removing `note_animation` does not turn this red — which
    // is exactly why `set_pane_focused` declares the animation rather than leaning on
    // the idle timeout being the longer of the two.
    assert_eq!(
        renderer.pacer.cadence(1.0 + FOCUS_FADE_SECONDS / 2.0),
        crate::cadence::Cadence::Active,
        "the pacer let the pane sleep in the middle of the fade"
    );

    // Turning around mid-fade starts from where the wash actually is, not from the
    // depth it was on its way to — a held `⌘]` strobes otherwise.
    let turn = 1.0 + FOCUS_FADE_SECONDS / 2.0;
    assert!(renderer.set_pane_focused(true, turn));
    assert!(
        (renderer.wash_alpha(turn) - middle).abs() < 1e-6,
        "the turn jumped from {middle} to {}",
        renderer.wash_alpha(turn)
    );
    assert!(
        renderer.unfocused_wash(viewport, turn).is_some(),
        "the pane that just took the keyboard has to fade out of its wash, not drop it"
    );

    let settled = turn + FOCUS_FADE_SECONDS;
    assert_eq!(renderer.wash_alpha(settled), 0.0);
    assert!(
        renderer.unfocused_wash(viewport, settled).is_none(),
        "a focused pane went on paying for the wash pass after the fade landed"
    );
}

/// Reduce Motion keeps the cue and drops the travel. The wash says
/// which pane takes the keys, which is information, so it arrives whole on the frame
/// `wake_once` already bought — and arms no fade for the frames after it.
#[test]
fn reduce_motion_gives_the_wash_whole_and_arms_no_fade() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.motion_enabled = false;
    assert!(renderer.set_pane_focused(false, 1.0));
    assert_eq!(
        renderer.wash_alpha(1.0),
        UNFOCUSED_WASH,
        "Reduce Motion still animated the wash in"
    );
    assert!(
        renderer.focus_fade_start.is_none(),
        "Reduce Motion armed a fade for frames nobody would draw differently"
    );
}

/// The wake is the whole reason the setter returns a bool: a pane that lost focus is
/// on its way to `Suspended`, and the caret it has to redraw sits over cells that are
/// already uploaded, so nothing else in the frame would ask for that repaint.
#[test]
fn losing_focus_buys_exactly_one_frame() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    // The shipped setting is off. This regression is specifically about the
    // energy-saving policy, so opt into that policy before exercising its one-frame
    // focus handoff.
    renderer.pacer.set_energy_saving(true);
    renderer.pacer.should_render(0.0);
    renderer.pacer.set_key(false);
    assert_eq!(
        renderer.pacer.cadence(1.0),
        crate::cadence::Cadence::Suspended,
        "an unfocused window with nothing to show should not be drawing"
    );

    assert!(renderer.set_pane_focused(false, 1.0));
    assert_eq!(
        renderer.pacer.cadence(1.0),
        crate::cadence::Cadence::Active,
        "the parked caret was never presented"
    );
    renderer.pacer.should_render(1.0);
    assert_eq!(
        renderer.pacer.cadence(2.0),
        crate::cadence::Cadence::Suspended,
        "one frame, not a stream of them"
    );
}

#[test]
fn cursor_blink_covers_both_grid_and_dock_surfaces() {
    assert!(cursor_blink_active(true, false, true, true), "grid caret");
    assert!(
        cursor_blink_active(true, true, false, true),
        "dock caret uses an off-grid synthetic row"
    );
    assert!(
        !cursor_blink_active(false, true, false, true),
        "the setting must still disable dock blink"
    );
    assert!(
        !cursor_blink_active(true, false, true, false),
        "DECTCEM-hidden cursors must not schedule wakeups"
    );
}

#[test]
fn input_method_anchors_to_the_visible_dock_caret() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;3;abc\x07", 0);
    renderer.session = Some(session);
    renderer.dock_geometry = Some(crate::elements::dock::DockGeometry {
        text_x: 100.0,
        baseline: 240.0,
        cell: 12.0,
        row_h: 28.0,
        row_top: 220.0,
        caret_cells: 3.0,
        hidden_cells: 0.0,
        face_set: 0,
    });

    assert_eq!(renderer.input_method_rect(), [136.0, 220.0, 12.0, 28.0]);
}

/// The dead-session rule, end to end against a shell that really exits: the footer
/// draws with the real code in it, the band it draws in is still reserved, the caret
/// goes, and the buffer is still there to be scrolled, selected and copied.
#[test]
fn a_dead_session_keeps_its_buffer_and_gains_a_footer() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // A real shell, a real command to leave on screen, and a real non-zero exit.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    session.write(b"echo mt-dead-7741\r");
    let mut printed = false;
    while std::time::Instant::now() < deadline && !printed {
        session.pump(0);
        printed = (0..session.rows()).any(|row| {
            (0..session.cols())
                .map(|c| session.cell(c, row).map_or(' ', |x| x.ch))
                .collect::<String>()
                .contains("mt-dead-7741")
        });
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(printed, "the shell never reached a prompt");
    session.write(b"exit 7\r");
    while std::time::Instant::now() < deadline {
        session.pump(0);
        if session.child_exited && session.child_exit().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        session.child_exit(),
        Some(mt_core::ChildExit::Exited(7)),
        "the session did not keep the code the shell exited with"
    );

    renderer.session = Some(session);
    renderer.cursor_source_ready = true;
    renderer.sync_exit_footer(0.0);

    assert!(renderer.exit_footer.is_some(), "no footer for a dead session");
    assert!(
        renderer.chrome_wanted().dock,
        "the footer's band was handed back to the grid, so it would overdraw rows"
    );
    assert!(
        renderer.cursor_quad().is_none(),
        "a caret still blinks over a session nothing can be typed into"
    );

    renderer.chrome_dirty = true;
    renderer.rebuild_overlay_layer(0.0);
    // `Role::Err` is the discriminating colour: nothing else in this layer — not the
    // status bar, not the header rule — draws a glyph in it.
    let failed = crate::elements::kit::Role::Err.color(&renderer.theme);
    assert!(
        renderer.top.glyphs.iter().any(|g| g.color == failed),
        "the exit code did not draw in the error role"
    );
    assert!(
        renderer.dock_geometry.is_none(),
        "the dock left geometry behind for a caret to travel to"
    );

    // The two-phase rebuild, forced rather than waited for. `child_exited` latches on
    // the reader's EOF and the status lands a pump or two later, so the footer is
    // normally built once with `status: None` and rebuilt when `waitpid` answers.
    // Driven straight to that first state here: a footer that did not rebuild would
    // read "zsh exited" for the rest of the window's life after an `exit 7`.
    renderer.exit_footer = Some(ExitFooterText {
        lead: "zsh exited".into(),
        failure: String::new(),
        status: None,
    });
    renderer.chrome_dirty = false;
    renderer.sync_exit_footer(0.0);
    let rebuilt = renderer.exit_footer.as_ref().expect("the footer was dropped");
    assert_eq!(
        rebuilt.failure, "7",
        "the footer did not pick the exit code up when waitpid finally answered"
    );
    assert!(
        renderer.chrome_dirty,
        "the rebuilt footer did not ask to be redrawn"
    );

    // §1's actual promise. The buffer is still readable, still selectable, and still
    // copyable — the footer is worthless if the thing it sits under has gone.
    assert!(
        renderer.scrollback_lines() >= 0.0,
        "the scrollback model broke on a dead session"
    );
    renderer.begin_selection((0, 0), 0.0);
    renderer.update_selection((40, 6), 0.0);
    let copied = renderer.selected_text();
    assert!(
        copied.is_some_and(|t| !t.is_empty()),
        "nothing could be selected and copied out of the dead session's buffer"
    );
}

/// §1.2: "one is what separates a keystroke from a paste."
#[test]
fn only_one_printable_character_counts_as_a_keystroke() {
    assert!(is_printable_keystroke(b"a"));
    assert!(is_printable_keystroke("ц".as_bytes()));
    assert!(is_printable_keystroke(" ".as_bytes()));
    // Return, Tab, Escape and the arrow keys are not characters arriving in a cell.
    assert!(!is_printable_keystroke(b"\r"));
    assert!(!is_printable_keystroke(b"\t"));
    assert!(!is_printable_keystroke(b"\x1b[A"));
    assert!(!is_printable_keystroke(b"\x7f"));
    // A paste renders in one frame with no wave (§1.2), so it is not a keypress.
    assert!(!is_printable_keystroke(b"ls -la"));
    assert!(!is_printable_keystroke(b""));
}

/// The asymmetry this closes: inside a program that draws its own prompt — `claude`,
/// a REPL, `fzf` — deleting a character animated and typing one did not. Removal is
/// authorized by the physical Backspace and therefore fires wherever the character
/// was; insertion had no path to the grid at all, because Keypress had been narrowed
/// to the dock. The gate here is the exact mirror of decay's.
#[test]
fn a_program_echoing_a_keystroke_gets_the_keypress_entrance() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // A command is running and drawing its own input line, so the dock has stood
    // down and the grid is the only place a typed character can be.
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]133;C\x07> hello", 0);
    renderer.session = Some(session);
    assert!(!renderer.dock_is_input(), "the dock must have stood down");
    let (col, row) = renderer.session.as_ref().map(Session::cursor).unwrap();
    let now = 10.0;

    // A repaint without a key is not typing, however small it is.
    renderer.note_typed_cells(now, &[row]);
    assert!(
        renderer.typed_run.is_none(),
        "an unauthorized repaint took the keypress entrance"
    );

    // The key, then the batch that echoed it. The cell claimed is the one the caret
    // stepped off — one character, whatever else the program redrew around it.
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row]);
    let run = renderer.typed_run.expect("the keystroke claimed nothing");
    assert_eq!((run.row, run.from, run.to), (row, col - 1, col - 1));
    assert_eq!(run.since_ms, renderer.clock.time_ms());

    // And one permit is one batch: the next repaint has nothing left to spend.
    renderer.typed_run = None;
    renderer.note_typed_cells(now, &[row]);
    assert!(renderer.typed_run.is_none());

    // A key pressed while unrelated output streams past claims nothing: the batch
    // never touched the row the caret is on.
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row + 3]);
    assert!(
        renderer.typed_run.is_none(),
        "a batch that missed the caret's row took the keypress entrance"
    );

    // With a view offset, the shader's view rows and the model's live rows disagree —
    // and they are converted rather than the event being withheld. The refusal that
    // used to stand here read as a scrolled-back edge case and was not one: §5's sparse
    // anchor holds the offset at 1 or 2 with the view at the live bottom, and a real
    // `claude` session fired Keypress on none of five keystrokes because of it.
    renderer.typed_run = None;
    renderer.applied_scroll_lines = 4;
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row]);
    let run = renderer
        .typed_run
        .expect("the offset withheld the entrance instead of converting it");
    assert_eq!(run.row, row, "the run is kept in the model's own space");
    assert_eq!(
        renderer.uniforms().typed_row,
        u32::from(row) + 4,
        "the uniform must name the view row the cells are actually drawn in"
    );

    // Pushed off the bottom by the same offset, it is withheld: there is no row to
    // animate, and `cursor_view_row` is the one place that decides that.
    renderer.typed_run = None;
    renderer.applied_scroll_lines = usize::from(renderer.layout.rows);
    renderer.input_typed.arm(now);
    renderer.note_typed_cells(now, &[row]);
    assert!(
        renderer.typed_run.is_none(),
        "a row scrolled off the bottom still took the entrance"
    );
    renderer.applied_scroll_lines = 0;
    renderer.typed_run = None;

    // §1.2's cap is eight, not one: consecutive keystrokes extend the run, so several
    // entrances are live at once — which is what `Heat`'s gradient along the line and
    // `Extrude`'s stacking are made of. Past eight the oldest end is given up.
    let mut expected_to = col - 1;
    for _ in 0..12 {
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(b"x", 0);
        let (col, row) = renderer.session.as_ref().map(Session::cursor).unwrap();
        renderer.input_typed.arm(now);
        renderer.note_typed_cells(now, &[row]);
        expected_to = col - 1;
    }
    let run = renderer.typed_run.expect("the run was dropped mid-word");
    assert_eq!(run.to, expected_to, "the newest key must always be in the run");
    assert_eq!(
        usize::from(run.to - run.from) + 1,
        MAX_LIVE_KEYPRESS,
        "the run outgrew §1.2's eight live cells"
    );
}

/// The trailing caret variants have to be measured in the same space
/// as the caret they trail. They were not: the ghosts were always placed from the
/// grid's own padding and cell width, so in the input dock `Smear`, `Phosphor` and
/// `Beam` drew their trail well to the left of the caret — on a surface whose text
/// begins after a chevron and a two-cell indent, never at the grid's margin.
#[test]
fn caret_ghosts_are_measured_in_the_surface_the_caret_is_on() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // At a prompt with a reported buffer, so the dock is the input surface.
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;3;abc\x07", 0);
    renderer.session = Some(session);
    let geometry = crate::elements::dock::DockGeometry {
        text_x: 300.0,
        baseline: 240.0,
        cell: 12.0,
        row_h: 28.0,
        row_top: 220.0,
        caret_cells: 20.0,
        hidden_cells: 0.0,
        face_set: 0,
    };
    renderer.dock_geometry = Some(geometry);
    assert!(renderer.dock_is_input(), "the dock must own input for this test");
    assert!(
        geometry.text_x > renderer.layout.pad_x + 100.0,
        "the two spaces have to differ for the test to mean anything"
    );

    renderer.cursor.set_variant(variants::CursorMotion::Smear, 1.0);
    let dt = 1.0 / 60.0;
    let mut now = 0.0;
    for i in 0..12 {
        now += dt;
        renderer.cursor.move_to(i * 4, renderer.layout.rows);
        renderer.cursor.update(now, dt, false);
    }
    assert!(!renderer.cursor.trail().is_empty(), "no trail to place");

    let caret = renderer.cursor_quad().expect("no caret");
    let mut buffer = [CursorQuad::default(); CURSOR_GHOST_MAX];
    let ghosts = renderer.cursor_ghosts(caret, &mut buffer);
    for ghost in ghosts {
        assert!(
            f64::from(ghost.origin[0]) >= geometry.text_x - 1.0,
            "a ghost at {} sits before the dock's own text origin {}",
            ghost.origin[0],
            geometry.text_x
        );
        assert!(
            f64::from(ghost.origin[0]) <= f64::from(caret.origin[0]) + 1.0,
            "a ghost led the caret it trails"
        );
    }
}

/// The renderer exists and the display link is active before the shell has had a
/// chance to write its prompt. The model's correct terminal default is a visible
/// caret at `(0, 0)`, but that default is not yet a real frame from the child.
#[test]
fn the_startup_model_cursor_is_not_drawn_before_pty_output() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    assert!(renderer.cursor_quad().is_none());

    renderer.cursor_source_ready = true;
    assert!(
        renderer.cursor_quad().is_some(),
        "the grid cursor did not return after terminal state became real"
    );
}

/// The reason the report exists, replayed: two prompts from a theme that rebuilds
/// `PROMPT` in its own `precmd`, so the OSC 133 `B` marker rides along on the first
/// and is gone by the second. Reading the input back off the screen gave an empty
/// dock from the second prompt on; the report does not care.
#[test]
fn the_dock_reads_the_reported_buffer_at_every_prompt() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };

    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07", 0);
    session
        .term_mut()
        .advance(b"\x1b]7784;buf;5;echo hello\x07echo hello", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));
    assert_eq!(dock_command(&session), ("echo hello", 5, ""));

    // Run it. The buffer is cleared as the line editor hands the command over.
    session
        .term_mut()
        .advance(b"\x1b]7784;buf;0;\x07\r\n\x1b]133;C\x07hello\r\n", 0);
    assert!(
        !dock_owns_input(&session, session.semantic_phase()),
        "a command is running"
    );

    // Second prompt: `A` still arrives — it hangs off `precmd`, which no theme takes
    // away — but `B` does not, because `PROMPT` was rebuilt without it.
    session
        .term_mut()
        .advance(b"\x1b]133;D;0\x07\x1b]133;A\x07\xe2\x9d\xaf ", 0);
    assert_eq!(
        session.command_blocks().next_back().unwrap().input_start,
        None
    );

    session
        .term_mut()
        .advance(b"\x1b]7784;buf;11;echo second\x07echo second", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));
    assert_eq!(dock_command(&session), ("echo second", 11, ""));
}

#[test]
fn the_dock_band_is_reserved_before_the_shell_has_said_anything() {
    let Ok(session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    // The state every session passes through: spawned, and the child has not reached
    // its first line-editor report yet. Under zsh that report *is* coming.
    assert!(
        session.edit_line().is_none(),
        "the shell reported before this test could look — rerun; the window this \
         checks is the first few milliseconds"
    );
    if !session.expects_edit_line() {
        eprintln!("not zsh, so no report is ever coming and no band is owed; skipping");
        return;
    }
    assert!(
        !dock_can_render(&session),
        "precondition: nothing to draw in the dock yet"
    );
    // …and the band is held anyway. Keying it off `edit_line` alone is what made the
    // grid go 27 rows → 25 the moment the report landed, regridding under a frame
    // that was already on screen and jumping the dock at every startup.
    assert!(
        session.expects_edit_line(),
        "a zsh session must say a report is coming, or the band cannot be reserved \
         ahead of it"
    );
}

/// GPU-08 / DRF-13: the test above checks the *ingredients* `chrome_wanted` reads —
/// `dock_can_render` false, `expects_edit_line` true — and never calls `chrome_wanted`
/// itself, so a change that keys the reservation off `dock_can_render` alone (reserve
/// on arrival, not on the report that is coming) left it green. This one calls the
/// function under test and fails rather than skips once the precondition holds, so a
/// regression reddens here instead of passing quietly a second time.
#[test]
fn chrome_wanted_reserves_the_dock_for_a_report_that_is_coming_not_only_one_that_arrived() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1600.0, 1000.0, 2.0);

    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    if !session.expects_edit_line() {
        eprintln!("not zsh, so no report is ever coming; this scenario cannot arise; skipping");
        return;
    }
    assert!(
        !dock_can_render(&session),
        "precondition: nothing to draw in the dock yet — rerun, the window this checks \
         is the first few milliseconds"
    );

    renderer.session = Some(session);
    assert!(
        renderer.chrome_wanted().dock,
        "chrome_wanted must reserve the band for a report that is COMING, not only one \
         that has already arrived — this is the call GPU-08's guard never made"
    );
}

#[test]
fn a_multiline_report_never_flattens_into_the_single_row_dock() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(
        b"\x1b]133;A\x07\x1b]7784;buf;8;for x in 1\\ndo echo $x\x07",
        0,
    );
    assert!(session.edit_line().unwrap().text().contains('\n'));
    assert!(!dock_can_render(&session));
    assert!(!dock_owns_input(&session, session.semantic_phase()));
}

/// A full-screen program owns the terminal — its layout, its scrolling, and its
/// cursor. The dock stands down entirely, which is what leaves one caret on screen
/// instead of the two `nvim` used to get.
#[test]
fn a_full_screen_program_takes_the_terminal_over() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;0;\x07", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));

    // `nvim`: run the command, then switch to the alternate screen.
    session.term_mut().advance(b"\x1b]133;C\x07\x1b[?1049h", 0);
    assert!(!dock_owns_input(&session, session.semantic_phase()));

    // Back out of it, and back to a prompt.
    session.term_mut().advance(
        b"\x1b[?1049l\x1b]133;D;0\x07\x1b]133;A\x07\x1b]7784;buf;0;\x07",
        0,
    );
    assert!(dock_owns_input(&session, session.semantic_phase()));
}

/// Everything the alternate screen does not cover: a `read` prompt, an ssh password,
/// `fzf --height`, a REPL. The program is reading, so the caret on screen is its own
/// and the dock has no business drawing a second one.
#[test]
fn a_program_reading_on_the_primary_screen_keeps_the_cursor() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 6,
        width_px: 640,
        height_px: 96,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07\x1b]7784;buf;3;ssh\x07ssh", 0);
    assert!(dock_owns_input(&session, session.semantic_phase()));

    session
        .term_mut()
        .advance(b"\r\n\x1b]133;C\x07password: ", 0);
    assert!(
        !dock_owns_input(&session, session.semantic_phase()),
        "the dock drew over a program that is reading"
    );
}

/// The design's caret rule: "the caret must never lag the character … the caret's
/// arrival is what tells the user the keystroke landed."
///
/// The dock's caret column comes from the geometry `draw_input_dock` produces, and
/// the caret used to be advanced *before* that rebuild — so it spent one frame
/// travelling to where the text had been on the previous frame while the new glyph
/// was already drawn. `Snap` is 0 ms and made it plain: the caret arrived a frame
/// after the character. This pins the order by driving a real frame.
#[test]
fn the_dock_caret_arrives_in_the_same_frame_as_the_glyph() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let report = |text: &str| {
        format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes()
    };
    session.term_mut().advance(b"\x1b]133;A\x07", 0);
    session.term_mut().advance(&report("ec"), 0);
    renderer.session = Some(session);
    renderer.start_clock(0.0);
    // `Snap` so the assertion is about the *frame*, not about an easing curve still
    // being in flight — every other variant is chasing this same target.
    renderer.motion.cursor = variants::CursorMotion::Snap;
    renderer.motion_enabled = true;

    renderer.prepare_frame_unpaced(0.016, 0.016);
    assert!(renderer.dock_is_input(), "the dock must own input for this test");
    let settled = renderer.cursor.position()[0];
    assert!(settled > 0.0, "the caret never reached the typed text");

    // One more character, then exactly one frame.
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(&report("ech"), 0);
    renderer.prepare_frame_unpaced(0.032, 0.016);

    assert_eq!(
        renderer.cursor.position()[0],
        settled + 1.0,
        "the caret was still a column behind the glyph a frame after it landed"
    );
}

/// §2's lift is armed from the content's own displacement, so the measurement must
/// not be able to see the lift itself — otherwise the first lift reads as a
/// displacement on the next pump and arms a second one, forever.
#[test]
fn the_feed_lift_is_not_a_displacement() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    let before = renderer.content_origin();
    renderer.scroll.note_feed(3.0, 1.0, false);
    // `apply_scroll` is what pushes the animator's offset into the row shift.
    renderer.apply_scroll(1.0);
    assert_ne!(renderer.scroll_shift, 0.0, "the lift never reached the rows");
    assert!(
        (renderer.content_origin() - before).abs() < 1e-9,
        "arming a lift moved the content origin by {}",
        renderer.content_origin() - before
    );

    // And halfway through it, too.
    for _ in 0..6 {
        renderer.scroll.advance(1.0 / 60.0);
        renderer.apply_scroll(1.0);
        assert!(
            (renderer.content_origin() - before).abs() < 1e-9,
            "the origin moved while the lift was in flight"
        );
    }
}

/// Drives output through the whole renderer — pump, animators, row buffer — and
/// watches how far the content moves between consecutive frames.
///
/// The New line variant's feed translate exists so the eye keeps its place when a
/// line arrives: the buffer's displacement is cancelled and the cancellation eased to
/// zero. Everything below is one question asked in different circumstances — *did any
/// frame move the content more than the eased curve's own first step?* A larger jump
/// is content teleporting, whatever produced it.
///
/// Deterministic on purpose. The shell is spawned but never spoken to; every byte
/// comes from `Session::feed_bytes`, which is the reader thread's own path. Driving
/// these through a real `zsh` measured the shell's scheduling instead — and the
/// scenarios that matter here (a `clear`, a rewrap, a full screen) are exactly the
/// ones whose timing a shell will not reproduce twice.
#[cfg(test)]
struct FeedProbe {
    renderer: Renderer,
    now: f64,
    /// The absolute buffer line being watched, and where it was last frame — with
    /// the lift subtracted back out, so what is left is the part of the motion no
    /// animation accounts for.
    tracked: f64,
    last_y: Option<f64>,
    /// The block whose **drawn** row is watched, and that row's y last frame.
    ///
    /// The row buffer is what the shader reads, and it is not a pure function of the
    /// quantities `content_origin` models: the fold displacement, the input card's
    /// pin and `apply_scroll`'s incremental path all write into it. Measuring the
    /// model and calling it the picture is how a jump hides from a green test.
    tracked_block: u32,
    last_block_y: Option<f64>,
    /// How many rows that block occupied last frame. When a block gains or loses a
    /// row the row this harness watches is a different line, and comparing the two is
    /// measuring the harness rather than the feed.
    last_block_rows: usize,
    worst_block: (f64, f64),
    /// The largest step taken on a frame where **no** lift was in flight. A step the
    /// animator did not produce is a teleport whatever its size.
    unanimated: (f64, f64),
    trace: bool,
    /// The largest single-frame displacement seen, in cells, when, and what the feed
    /// and the buffer were doing on either side of it.
    worst: (f64, f64),
    worst_detail: String,
    /// Set while the harness is doing something whose motion is not the feed's.
    excluded: bool,
}

#[cfg(test)]
impl FeedProbe {
    const DT: f64 = 1.0 / 60.0;

    fn new(width: f64, height: f64) -> Option<Self> {
        let ctx = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT).ok()?;
        let mut renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0).ok()?;
        renderer.resize(width, height, 2.0);
        renderer.start_clock(0.0);
        // Motion explicitly on: `Renderer::new` reads the user's own settings file, so
        // a developer with Reduce Motion enabled would otherwise be testing nothing.
        renderer.motion_enabled = true;
        renderer.motion.scale = 1.0;
        // Never poll the settings file. A reload regrids, and a regrid moves every
        // pixel this probe measures — which is how four font-size tests in this same
        // binary used to displace a page the user was reading by up to twelve cells.
        renderer.last_settings_poll = f64::INFINITY;
        let session = mt_core::Session::spawn(renderer.win_size()).ok()?;
        renderer.session = Some(session);

        let mut probe = Self {
            renderer,
            now: 0.0,
            tracked: 0.0,
            last_y: None,
            worst: (0.0, 0.0),
            tracked_block: 0,
            last_block_y: None,
            last_block_rows: 0,
            worst_block: (0.0, 0.0),
            unanimated: (0.0, 0.0),
            trace: false,
            worst_detail: String::new(),
            excluded: true,
        };
        // Let the shell's own prompt land and settle, so the only bytes after this are
        // the harness's. Nothing is written to the child, so it stays quiet.
        probe.frames(90);
        probe.reanchor();
        Some(probe)
    }

    /// One frame: the pump and every animator, exactly as the app runs them.
    fn frame(&mut self) {
        self.now += Self::DT;
        let joined = self
            .renderer
            .session
            .as_ref()
            .is_some_and(mt_core::Session::history_joins_screen);
        self.renderer.poll_session(self.now);
        self.renderer.prepare_frame_unpaced(self.now, Self::DT);
        let now_joined = self
            .renderer
            .session
            .as_ref()
            .is_some_and(mt_core::Session::history_joins_screen);
        if self.trace && joined != now_joined {
            println!(
                "  t={:.3} joins {joined} -> {now_joined} | content {} history {:.0}",
                self.now,
                self.renderer
                    .session
                    .as_ref()
                    .map_or(0, |s| s.content_rows()),
                self.renderer.scrollback_lines(),
            );
        }

        // Where the tracked line actually is, lift included — the position the user
        // sees. A frame that moves it a whole row is a step, whether a curve produced
        // it or not: an animation that fast is not smoothing anything.
        let cell = self.renderer.layout.cell_h;
        let y = self.renderer.absolute_line_y(self.tracked);
        if let Some(previous) = self.last_y {
            let jump = (y - previous).abs() / cell;
            if !self.excluded && jump > self.worst.0 {
                self.worst = (jump, self.now);
                self.worst_detail = format!(
                    "feed {:.2} history {:.0} scrollLines {} shift {:.1} anchor {:.1} \
                     cadence {:?}",
                    self.renderer.scroll.feed_offset(),
                    self.renderer.scrollback_lines(),
                    self.renderer.applied_scroll_lines,
                    self.renderer.scroll_shift,
                    self.renderer.feed_anchor_shift(),
                    self.renderer.pacer.cadence(self.now),
                );
            }
        }
        self.last_y = Some(y);

        // And the same question asked of the row that is actually drawn.
        // The block's **last** row, not its first: a block's top rows scroll off one
        // by one, so `find` hands back a different content line every time and reads
        // as a row that is standing still while the buffer moves under it. The bottom
        // row is the same line until the whole block is gone.
        let block_rows = self
            .renderer
            .rows
            .iter()
            .filter(|row| row.block == self.tracked_block && self.tracked_block != 0)
            .count();
        let same_span = block_rows == self.last_block_rows;
        self.last_block_rows = block_rows;
        if let Some(row) = self
            .renderer
            .rows
            .iter()
            .rfind(|row| row.block == self.tracked_block && self.tracked_block != 0)
            .filter(|_| same_span)
        {
            let y = f64::from(row.y);
            if let Some(previous) = self.last_block_y {
                let jump = (y - previous).abs() / cell;
                if !self.excluded && jump > self.worst_block.0 {
                    self.worst_block = (jump, self.now);
                }
                if !self.excluded
                    && !self.renderer.scroll.feed_is_animating()
                    && jump > self.unanimated.0
                {
                    self.unanimated = (jump, self.now);
                    self.worst_detail = format!(
                        "y {:.1} -> {:.1} | origin {:.1} anchor {:.1} shift {:.1} \
                         history {:.0} lines {} rows {}",
                        previous,
                        y,
                        self.renderer.content_origin(),
                        self.renderer.feed_anchor_shift(),
                        self.renderer.scroll_shift,
                        self.renderer.scrollback_lines(),
                        self.renderer.applied_scroll_lines,
                        self.renderer.layout.rows,
                    );
                }
                if self.trace && jump > 0.01 {
                    println!(
                        "  t={:.3} row.y {:8.1} step {:+.2} cells | feed {:.2} shift {:.1} \
                         anchor {:.1} history {:.0} lines {}",
                        self.now,
                        y,
                        (y - previous) / cell,
                        self.renderer.scroll.feed_offset(),
                        self.renderer.scroll_shift,
                        self.renderer.feed_anchor_shift(),
                        self.renderer.scrollback_lines(),
                        self.renderer.applied_scroll_lines,
                    );
                }
            }
            self.last_block_y = Some(y);
        } else {
            self.last_block_y = None;
        }
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.frame();
        }
    }

    /// Queues output and runs it out, including the feed lift it arms.
    ///
    /// Frames are drawn only while the **pacer** asks for them, which is how the app
    /// works and is the only way this harness can see a lift that has been armed for
    /// longer than the pacer was told to stay awake: an unpaced `for _ in 0..20` would
    /// hand it frames it would never get from a quiet shell, and the slide would
    /// finish in the test and freeze in the product.
    fn emit(&mut self, bytes: &[u8]) {
        if let Some(session) = self.renderer.session.as_mut() {
            session.feed_bytes(bytes);
        }
        // A couple of frames for the pump to see the bytes at all.
        self.frames(3);
        for _ in 0..600 {
            if self.renderer.pacer.cadence(self.now) != crate::cadence::Cadence::Active {
                break;
            }
            self.frame();
        }
        // And settle whatever the pacer has stopped paying for.
        self.frames(3);
    }

    /// Re-reads the tracked line. Used after a rewrap, where the line the harness was
    /// watching is not the same line any more.
    fn reanchor(&mut self) {
        self.tracked = self.renderer.scrollback_lines();
        self.last_y = None;
        // The newest block on screen: it stays there while short commands run below
        // it, which is exactly the content the report says jerks.
        self.tracked_block = self
            .renderer
            .rows
            .iter()
            .map(|row| row.block)
            .max()
            .unwrap_or(0);
        self.last_block_y = None;
        self.last_block_rows = self
            .renderer
            .rows
            .iter()
            .filter(|row| row.block == self.tracked_block)
            .count();
        self.excluded = false;
    }

    /// A whole command: prompt, the typed line, the run marker, its output, the exit.
    ///
    /// The OSC 133 markers are not decoration here — they move the session between
    /// Input and Output, which reserves and reclaims the dock's band, which changes
    /// the grid's row count on **every command**. That is the geometry change the feed
    /// has to absorb, and a test that skipped the markers would not exercise it.
    fn command(&mut self, typed: &str, output_lines: usize) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07");
        bytes.extend_from_slice(
            format!("\x1b]7784;buf;{};{typed}\x07", typed.chars().count()).as_bytes(),
        );
        bytes.extend_from_slice(typed.as_bytes());
        self.emit(&bytes);

        let mut run = Vec::new();
        run.extend_from_slice(b"\x1b]7784;buf;0;\x07\r\n\x1b]133;C\x07");
        for line in 0..output_lines {
            run.extend_from_slice(format!("out {line}\r\n").as_bytes());
        }
        run.extend_from_slice(b"\x1b]133;D;0\x07");
        self.emit(&run);
    }

    /// A window resize. The settle animates the rewrap from each row's own
    /// previous position — a motion measured in row space, which this harness's
    /// line-space measurement cannot see — so the rewrap itself is excluded and the
    /// tracked line re-read after it.
    fn resize(&mut self, width: f64, height: f64) {
        self.excluded = true;
        self.renderer.resize(width, height, 2.0);
        self.frames(40);
        self.reanchor();
    }

    /// Waits for the shell's own prompt, driving real frames while it comes.
    fn wait_for_shell(&mut self) {
        for _ in 0..400 {
            self.frame();
            std::thread::sleep(std::time::Duration::from_millis(4));
            if self
                .renderer
                .session
                .as_ref()
                .is_some_and(|s| s.content_rows() > 0)
            {
                break;
            }
        }
        self.frames(30);
    }

    /// Types into the real child and runs the frames its answer produces.
    fn type_command(&mut self, keys: &str) {
        let now = self.now;
        self.renderer.send_input(keys.as_bytes(), now, false);
        for _ in 0..120 {
            self.frame();
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
    }

    fn rows(&self) -> usize {
        usize::from(self.renderer.layout.rows)
    }

    /// Runs frames until the child has stopped changing the live screen.
    ///
    /// [`Self::new`] pumps ninety frames without sleeping — under twenty milliseconds
    /// of wall clock, less than a real shell takes to reach its first prompt. So
    /// whether a probe starts with the prompt on screen or with nothing at all is
    /// decided by the machine, and the prompt can land in the middle of any later
    /// measurement. Measured here: with the stock wrapper the screen held **zero**
    /// rows for the whole 0.11 s of this test, so the shell it spawns never got a word
    /// in. Waiting for the row count to hold still makes the start state one thing —
    /// the shell has said everything it is going to say — which is the state §5 is
    /// about. Bounded either way: a shell that never prints costs the 1.6 s ceiling
    /// and the test then measures the empty screen it really has.
    fn settle_shell(&mut self) {
        self.excluded = true;
        let mut last = None;
        let mut stable = 0;
        for _ in 0..400 {
            self.frame();
            std::thread::sleep(std::time::Duration::from_millis(4));
            let rows = self
                .renderer
                .session
                .as_ref()
                .map(mt_core::Session::content_rows);
            if rows == last && rows.is_some_and(|rows| rows > 0) {
                stable += 1;
                if stable >= 25 {
                    break;
                }
            } else {
                stable = 0;
                last = rows;
            }
        }
        self.reanchor();
    }

    /// §5 stated without a slack constant: the anchor holds **every** row the live
    /// screen is not using, so the feed rests on the dock rather than floating.
    ///
    /// The row count is *read*, never assumed. What is on a fresh live screen is
    /// whatever the developer's own `$SHELL` printed, and this test used to assert
    /// `gap > rows - 4` — which says "the prompt is under four rows" in the arithmetic
    /// and says nothing at all in the prose. Measured: with a four-row prompt it
    /// failed 20/20 and with a one-row prompt passed 20/20, while `blank` was
    /// `rows - used` and `scroll.position()` was zero in both — the anchor was right
    /// every time and the constant was wrong. Stating the whole equality instead is
    /// also strictly tighter: an anchor one row short passed the old form.
    ///
    /// It asserts more than the geometry, so know where to call it: the whole gap is
    /// blank only while **nothing else has spent it**, meaning `anchor_gap`'s `fill`
    /// is zero — history has none to give, or `history_joins_screen` says it may not —
    /// and `scroll.position()` is zero. Both hold at the two call sites (a session
    /// that has never scrolled; a `clear`, which cuts the screen loose from history).
    /// Somewhere scrolled back, this is the wrong question to ask.
    fn assert_on_the_dock(&self, what: &str) {
        let rows = f64::from(self.renderer.layout.rows);
        let used = f64::from(self.renderer.session.as_ref().map_or(0, feed_used_rows));
        let gap = f64::from(self.renderer.feed_anchor_shift()) / self.renderer.layout.cell_h;
        assert!(
            (gap - (rows - used)).abs() < 0.01,
            "{what}: the feed is off the dock — {gap:.2} blank rows over {used} live \
             of {rows}, so {:.2} rows went somewhere else",
            rows - used - gap
        );
    }

    /// Output big enough to replace the screen. §2 degrades there by design — nothing
    /// the eye was following is still on it — so the burst itself is excluded and what
    /// is asserted is that everything *after* it is smooth again.
    fn burst(&mut self, lines: usize) {
        self.excluded = true;
        self.command("seq", lines);
        self.reanchor();
    }

    /// The property, stated exactly: **nothing moves unless a lift is moving it.**
    ///
    /// A per-frame ceiling cannot say that on its own. The lift's velocity is bounded
    /// by the animator (`scroll::the_lift_stays_under_a_row_per_frame_up_to_its_limit`)
    /// but the bound rises with the distance, so a cell count tight enough to catch a
    /// teleport of two rows would fail a legitimate seventeen-row slide. What
    /// separates the two is not how far the content went in a frame — it is whether
    /// anything was animating it.
    ///
    /// [`Self::check_tight`] is the stronger form, for the scenarios whose
    /// displacements are one or two rows.
    fn check(&self, what: &str) {
        assert!(
            self.unanimated.0 < 0.5,
            "{what}: the buffer moved {:.2} cells at t={:.2}s with no lift under it ({})",
            self.unanimated.0,
            self.unanimated.1,
            self.worst_detail
        );
    }

    /// For scenarios that only ever move the feed a row or two — where a missed lift
    /// is itself a sub-row step and the loose ceiling would not see it.
    fn check_tight(&self, what: &str) {
        self.check_within(what, 0.5);
    }

    fn check_within(&self, what: &str, cap: f64) {
        assert!(
            self.worst_block.0 < cap,
            "{what}: a drawn row moved {:.2} cells in one frame at t={:.2}s",
            self.worst_block.0,
            self.worst_block.1
        );
        assert!(
            self.worst.0 < cap,
            "{what}: the buffer moved {:.2} cells in one frame at t={:.2}s — §2's \
             lift did not cover the displacement ({})",
            self.worst.0,
            self.worst.1,
            self.worst_detail
        );
    }
}

/// The report through a **real shell**: `git`, then `1`, `2`, `3`, `4`, `1`, `2`.
///
/// The synthetic byte stream lands a command's output in one pump. A real `zsh` does
/// not: the prompt, the echo, the output and the next prompt arrive split across
/// however many pumps the reader thread happens to fill, each arming its own lift.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_real_shell_git_then_short_commands() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    // Let the real prompt arrive.
    probe.wait_for_shell();
    probe.type_command("git\r");
    probe.reanchor();
    println!("--- tracking block {} ---", probe.tracked_block);
    probe.trace = true;
    for command in ["1\r", "2\r", "3\r", "4\r", "1\r", "2\r"] {
        probe.type_command(command);
    }
    println!(
        "worst drawn-row step {:.2} cells at t={:.2}s",
        probe.worst_block.0, probe.worst_block.1
    );
}

/// **R0x-05 — what the e2e scroll assertion is actually measuring.**
///
/// RED-03 recorded `content moved 65.0px (expected 13.0)` — read as a mysterious 5x.
/// It is not a factor: `cell_h` is 52.0 here, the loop's step is `0.25` rows
/// (`e2e.rs:1189`), so 65.0 is `cell_h + 0.25 * cell_h` — **one whole line on top of the
/// step**, and the 5 is `1 + 1/step`. At a step of 0.5 the same event reads 3x.
///
/// The e2e assertion reads `content_origin_pixels` before and after one scroll step and
/// attributes the whole delta to the gesture. `content_origin` sums a whole-line term and
/// a sub-line term (`content_origin`, above) and the gesture moves only the sub-line one.
/// This separates them: the gesture arm reads exactly 1.00x expected on every one of 64
/// steps, in both directions, with and without a frame between — so the gesture cannot
/// produce the extra cell. The feed arm moves the same quantity by **whole multiples of
/// `cell_h` with no gesture at all**, which leaves it as the only mover standing.
#[test]
#[ignore = "diagnostic; drives a real session"]
fn probe_r0x05_feed_moves_the_quantity_the_scroll_assertion_reads() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        println!("no GPU context; skipping");
        return;
    };
    let cell_h = probe.renderer.layout.cell_h;
    for lines in [1usize, 1, 2, 4] {
        let before = probe.renderer.content_origin();
        probe.command("seq", lines);
        probe.frames(30);
        let after = probe.renderer.content_origin();
        let moved = after - before;
        println!(
            "{lines} line(s) of output, no gesture: content_origin moved {moved:+.1} px \
             = {:+.2} cells (cell_h {cell_h:.1})",
            moved / cell_h
        );
    }

    // The e2e loop's own shape: sixteen quarter-row steps each way, reading the same
    // quantity between every pair. `frames(0)` deliberately — the e2e harness does not
    // pump frames between `scroll_history_for_test` calls either.
    probe.burst(probe.rows() * 3);
    for (label, frames_between) in [("no frame between steps", 0usize), ("one frame", 1)] {
        for direction in [0.25f64, -0.25] {
            let mut worst: (f64, usize) = (1.0, 0);
            let mut steps = Vec::new();
            let mut before = probe.renderer.content_origin();
            for index in 0..16 {
                let now = probe.now;
                probe.renderer.scroll_drag(direction, now);
                for _ in 0..frames_between {
                    probe.frame();
                }
                let after = probe.renderer.content_origin();
                let moved = after - before;
                let ratio = moved / (direction * cell_h);
                steps.push(format!("{ratio:.2}"));
                if (ratio - 1.0).abs() > (worst.0 - 1.0).abs() {
                    worst = (ratio, index);
                }
                before = after;
            }
            println!(
                "{label}, {direction:+.2}/step: worst step {:.2}x expected at index {} | {}",
                worst.0,
                worst.1,
                steps.join(" ")
            );
        }
    }
}

/// What the per-frame additions cost, in nanoseconds, against a 16.7 ms frame.
///
/// Two things now run on every frame that did not before: `apply_scroll`, which
/// pushes the anchor's fill and the scroll position into the model, and
/// `note_feed_displacement`, which measures how far the content moved. Min-of-N
/// rather than the mean — the mean measures the machine's other work.
#[test]
#[ignore = "diagnostic; prints timings"]
fn probe_per_frame_cost() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 2);

    // A batch per sample: one call is under the timer's resolution. Min of the batch
    // means, so the machine's other work cannot make this look worse than it is.
    const BATCH: u32 = 2_000;
    let time = |label: &str, mut f: Box<dyn FnMut(&mut Renderer)>, probe: &mut FeedProbe| {
        for _ in 0..BATCH {
            f(&mut probe.renderer);
        }
        let mut best = f64::MAX;
        for _ in 0..20 {
            let start = std::time::Instant::now();
            for _ in 0..BATCH {
                f(&mut probe.renderer);
            }
            best = best.min(start.elapsed().as_secs_f64() / f64::from(BATCH) * 1e9);
        }
        println!("  {label:28} {best:8.1} ns");
    };

    println!("per-frame additions, quiet terminal, {} rows:", rows);
    time(
        "content_origin",
        Box::new(|r| {
            std::hint::black_box(r.content_origin());
        }),
        &mut probe,
    );
    time(
        "apply_scroll",
        Box::new(|r| r.apply_scroll(1.0)),
        &mut probe,
    );
    time(
        "note_feed_displacement",
        Box::new(|r| r.note_feed_displacement(1.0)),
        &mut probe,
    );
    // Not per frame — per scroll event and once per pump — but it is the one thing a
    // wheel notch newly pays for, so it belongs on the same scale as the frame budget.
    time(
        "max_scroll",
        Box::new(|r| {
            std::hint::black_box(r.max_scroll());
        }),
        &mut probe,
    );
    // Does the anchor's fill flicker? Every change re-pushes the model's view offset,
    // which marks every row dirty and rebuilds the grid — cheap once, not per frame.
    let mut changes = 0u32;
    let mut previous = probe.renderer.applied_scroll_lines;
    let before = probe.renderer.scrollback_lines();
    probe.command("echo", 4);
    for _ in 0..120 {
        probe.frame();
        if probe.renderer.applied_scroll_lines != previous {
            changes += 1;
            previous = probe.renderer.applied_scroll_lines;
        }
    }
    println!(
        "  view offset changed {changes}x across one command ({} -> {} lines of history)",
        before, probe.renderer.scrollback_lines()
    );

    // What the dock's band used to cost twice per command. Measured on a scrollback
    // worth having, because that is what the cost scales with.
    for chunk in 0..12 {
        let mut bytes = Vec::new();
        for line in 0..200 {
            bytes.extend_from_slice(
                format!("history line {chunk}-{line} with some text on it\r\n").as_bytes(),
            );
        }
        if let Some(session) = probe.renderer.session.as_mut() {
            session.feed_bytes(&bytes);
        }
        probe.frames(4);
    }
    let size = probe.renderer.win_size();
    let mut best = f64::MAX;
    for _ in 0..20 {
        let start = std::time::Instant::now();
        if let Some(session) = probe.renderer.session.as_mut() {
            session.resize(size, false);
        }
        best = best.min(start.elapsed().as_secs_f64() * 1e6);
    }
    println!(
        "  one buffer rewrap            {best:8.1} us ({} lines of history)",
        probe.renderer.scrollback_lines()
    );

    let mut frames = 0u32;
    let start = std::time::Instant::now();
    let mut best = std::time::Duration::from_secs(1);
    while frames < 400 {
        let at = std::time::Instant::now();
        probe.frame();
        best = best.min(at.elapsed());
        frames += 1;
    }
    println!(
        "  {:28} {:6} ns (min of {frames}, {:.1} ms total)",
        "whole frame",
        best.as_nanos(),
        start.elapsed().as_secs_f64() * 1000.0
    );
}

/// `clear` on a real shell, with no completion list in the way to swallow the keys.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_real_shell_clear() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.wait_for_shell();
    probe.type_command("git\r");
    let content = |probe: &FeedProbe| {
        probe
            .renderer
            .session
            .as_ref()
            .map_or(0, |s| s.content_rows())
    };
    println!(
        "after git    content {:2} history {:3.0} joins {}",
        content(&probe),
        probe.renderer.scrollback_lines(),
        probe.renderer.session.as_ref().is_some_and(mt_core::Session::history_joins_screen),
    );
    probe.type_command("clear\r");
    println!(
        "after clear  content {:2} history {:3.0} joins {} anchor {:.1} rows, viewLines {}",
        content(&probe),
        probe.renderer.scrollback_lines(),
        probe.renderer.session.as_ref().is_some_and(mt_core::Session::history_joins_screen),
        f64::from(probe.renderer.feed_anchor_shift()) / probe.renderer.layout.cell_h,
        probe.renderer.applied_scroll_lines,
    );
}

/// The completion-list report: `git`, then `git s` + Tab, then backspace it away.
///
/// The list scrolls content into history and is then erased, which leaves the *live
/// screen* sparse while the buffer is not. Prints what the bottom anchor thinks.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_completion_list_leaves_a_gap() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.wait_for_shell();
    let report = |probe: &FeedProbe, label: &str| {
        let content = probe
            .renderer
            .session
            .as_ref()
            .map_or(0, |s| s.content_rows());
        println!(
            "{label:24} rows {:2} content {:2} history {:3.0} anchor {:6.1} \
             ({:.1} rows) scrollLines {}",
            probe.renderer.layout.rows,
            content,
            probe.renderer.scrollback_lines(),
            probe.renderer.feed_anchor_shift(),
            f64::from(probe.renderer.feed_anchor_shift()) / probe.renderer.layout.cell_h,
            probe.renderer.applied_scroll_lines,
        );
        println!(
            "                         joins {}",
            probe
                .renderer
                .session
                .as_ref()
                .is_some_and(mt_core::Session::history_joins_screen)
        );
    };
    report(&probe, "fresh prompt");
    probe.type_command("git\r");
    report(&probe, "after `git`");
    probe.reanchor();
    probe.trace = true;
    probe.type_command("git s");
    probe.type_command("\t");
    report(&probe, "after Tab");
    println!(
        "  worst drawn-row step through the list {:.2} cells, unanimated {:.2}",
        probe.worst_block.0, probe.unanimated.0
    );
    for _ in 0..5 {
        probe.type_command("\x7f");
    }
    report(&probe, "after backspaces");
    probe.trace = true;
    probe.type_command("clear\r");
    report(&probe, "after clear");
}

/// The report's second form: `1`, `2`, `3` typed **fast**, over and over, so each
/// command's lift is armed while the previous one is still in flight.
#[test]
#[ignore = "diagnostic; drives a real shell"]
fn probe_real_shell_fast_commands() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        eprintln!("not zsh; skipping");
        return;
    }
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.wait_for_shell();
    probe.type_command("git\r");
    probe.reanchor();
    println!("--- tracking block {} ---", probe.tracked_block);
    probe.trace = true;
    for _ in 0..5 {
        for command in ["1\r", "2\r", "3\r"] {
            let now = probe.now;
            probe.renderer.send_input(command.as_bytes(), now, false);
            // A fast typist: the next Return lands well inside the last lift.
            for _ in 0..10 {
                probe.frame();
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
        }
    }
    for _ in 0..90 {
        probe.frame();
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    println!(
        "worst drawn-row step {:.2} cells at t={:.2}s",
        probe.worst_block.0, probe.worst_block.1
    );
}

/// The report, verbatim: `git`, then `1`, `2`, `3`, `4`, `1`, `2`.
#[test]
#[ignore = "diagnostic; prints the drawn row's y per frame"]
fn probe_git_then_short_commands() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        return;
    };
    probe.burst(25);
    println!("--- tracking block {} ---", probe.tracked_block);
    probe.trace = true;
    for command in ["1", "2", "3", "4", "1", "2"] {
        probe.command(command, 1);
    }
    println!(
        "worst drawn-row step {:.2} cells at t={:.2}s",
        probe.worst_block.0, probe.worst_block.1
    );
}

/// The base case: an empty terminal, one short command at a time.
///
/// The sparse-screen bottom anchor is what holds a nearly-empty feed on the dock, and
/// it is a step function of an integer row count — every row of output takes a whole
/// cell out of it at once. The lift is what turns that into a slide.
#[test]
fn short_commands_on_an_empty_terminal_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    for command in ["1", "2", "test"] {
        probe.command(command, 1);
    }
    probe.check_tight("short commands on an empty terminal");
}

/// A command whose output fills more of the screen than the anchor had left.
#[test]
fn a_long_output_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.command("git log", 8);
    probe.check("a long output");
}

/// The screen full and history behind it — the anchor is spent, so every arriving row
/// pushes a row into history instead. The displacement is the same size; its cause is
/// not, which is exactly why the lift is armed from the displacement.
#[test]
fn commands_on_a_full_screen_with_history_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 3);
    assert!(probe.renderer.scrollback_lines() > 0.0, "no history was built");

    for (command, lines) in [("1", 1), ("2", 1), ("build", 6), ("test", 1)] {
        probe.command(command, lines);
    }
    probe.check("commands on a full screen");
}

/// `clear` erases the screen without touching history, so the prompt after it re-uses
/// lines the terminal has already reached: the high-water line does not move at all
/// while the feed really does. This is the case the old row-count proxy was blindest
/// to, and everything after a `clear` has to be as smooth as everything before it.
#[test]
fn a_clear_and_the_commands_after_it_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 2);
    probe.emit(b"\x1b[H\x1b[2J");
    probe.reanchor();
    for command in ["1", "2", "test"] {
        probe.command(command, 1);
    }
    // The loose form: the first command after a clear refills the anchor's whole gap,
    // which is a real multi-row lift rather than the row-or-two the strict cap is for.
    probe.check("after a clear");
}

/// §5's anchor, in the three shapes a sparse live screen comes in.
///
/// The reported bug and its mirror image: a completion list scrolls the screen into
/// history and is then erased, leaving seven rows over a deep buffer. Holding the
/// whole gap blank pins those seven on the dock under half a window of nothing, and
/// makes the wheel feel dead because the blank is the first thing a scroll spends.
/// Dropping the gap floats them at the top with the blank *under* them, which is the
/// same complaint upside down. History fills it — except where the user asked for a
/// blank feed.
#[test]
fn the_anchor_fills_with_history_but_not_after_a_clear() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    // The live screen this measures belongs to the developer's own shell, so wait for
    // it rather than for ninety unpaced frames. Without this the test asserts against
    // whichever half-landed prompt the machine happened to produce.
    probe.settle_shell();
    let rows = probe.rows();

    // A session that has never scrolled sits on the dock, gap and all. §5's case.
    probe.assert_on_the_dock("a fresh session");

    // Fill the screen and push a good deal into history.
    probe.burst(rows * 3);
    assert_eq!(
        probe.renderer.feed_anchor_shift(),
        0.0,
        "a full screen should hold no gap at all"
    );

    // A completion list closing: erase everything below a row partway down, which is
    // what leaves the live screen sparse over a buffer that is not.
    probe.emit(format!("\x1b[{};1H\x1b[J", rows / 3).as_bytes());
    assert_eq!(
        probe.renderer.feed_anchor_shift(),
        0.0,
        "the gap was left blank while history could have filled it"
    );
    assert!(
        probe.renderer.applied_scroll_lines > 0,
        "no history was pulled in to fill the gap"
    );

    // `clear` is the opposite instruction: the blank is the point.
    probe.emit(b"\x1b[H\x1b[2J");
    assert_eq!(
        probe.renderer.applied_scroll_lines, 0,
        "`clear` put the history it was asked to hide straight back on screen"
    );
    probe.assert_on_the_dock("`clear`");
}

/// RD-01, at the layer the owner sees it: **where the bottom stop is** after a TUI
/// repaints the whole screen.
///
/// The report — content above the frame hidden after a window resize, all of it back
/// on one pixel of scroll, hidden again at the bottom stop — is `anchor_gap` returning
/// `(gap blank, 0 fill)` where it owes `(0 blank, gap fill)`. Nothing is lost at any
/// point: the buffer holds the same lines either way, which is why a scroll reveals
/// them, and why the split is the thing to assert rather than the text.
///
/// The byte shape is measured, not invented — `CUP home`, `EL 2` + `CUD 1` down the
/// screen, frame redrawn from row 0, which is what `claude` emits on `SIGWINCH`.
/// A one-row error in the split is a visible band of blank, so this asserts equality.
#[test]
fn a_tui_repaint_leaves_the_bottom_stop_showing_history_not_blank() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.settle_shell();
    let rows = probe.rows();

    probe.burst(rows * 3);
    let history = probe.renderer.scrollback_lines();
    assert!(history > 0.0, "nothing in history for the anchor to fill with");

    let mut repaint = b"\x1b[H".to_vec();
    for _ in 0..rows {
        repaint.extend_from_slice(b"\x1b[2K\x1b[1B");
    }
    repaint.extend_from_slice(b"\x1b[H");
    for line in 0..6 {
        repaint.extend_from_slice(format!("frame row {line}\r\n").as_bytes());
    }
    probe.emit(&repaint);

    let used = usize::from(probe.renderer.session.as_ref().map_or(0, feed_used_rows));
    let gap = rows - used;
    assert!(
        gap > 0,
        "the repaint left no gap ({used} of {rows} rows used), so the anchor is not \
         under test at all"
    );
    assert!(
        history >= gap as f64,
        "history ({history}) is shallower than the gap ({gap}), so a zero fill would \
         be honest rather than the defect"
    );

    // The bottom stop: the view has not been scrolled, so this is `p = 0`.
    assert_eq!(probe.renderer.scroll.position(), 0.0, "not at the bottom stop");
    let (blank, fill) = probe.renderer.anchor_gap();
    assert_eq!(
        (blank, fill),
        (0.0, gap),
        "at the bottom stop the anchor held {blank} rows blank and filled {fill} from \
         a {history}-line history; the repaint's `EL 2` on row 0 was read as `clear` \
         and the content above the frame is hidden until the view moves (RD-01)"
    );
}

/// A resize on an empty viewport, then the same commands.
#[test]
fn a_resize_with_an_empty_viewport_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.resize(1100.0, 1300.0);
    for command in ["1", "2"] {
        probe.command(command, 1);
    }
    probe.check_tight("after a resize with an empty viewport");
}

/// The reported scenario: a long output, a resize, then short commands.
///
/// Measured before the fix, on a real shell: the buffer teleported **4.00 cells** on
/// each short command, and 4.30 on one where the anchor moved the other way. §2's lift
/// was armed from the terminal's high-water line and the anchor's row count — two
/// proxies, neither of which is the displacement.
#[test]
fn a_resize_after_a_long_output_then_short_commands_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 2);
    probe.resize(1100.0, 1200.0);
    for command in ["1", "2", "test"] {
        probe.command(command, 1);
    }
    probe.check_tight("a resize after a long output");
}

/// Growing the window is the other direction: rows appear, the anchor takes them back
/// and the feed is pushed *down*. A lift that could only ever slide upward left this
/// as a teleport.
#[test]
fn a_window_that_grows_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1000.0, 900.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.command("seq", 6);
    probe.resize(1400.0, 1500.0);
    for command in ["1", "2"] {
        probe.command(command, 1);
    }
    probe.check("a window that grows");
}

/// The find panel is chrome over the grid, and `⌘F` must not move the feed under it.
#[test]
fn opening_and_closing_find_never_jumps() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    probe.command("seq", 6);
    probe.reanchor();

    let now = probe.now;
    probe.renderer.toggle_overlay(overlay::Kind::Find, now);
    probe.frames(30);
    let dump = |probe: &FeedProbe, label: &str| {
        println!(
            "{label:12} rows {:2} origin {:8.1} anchor {:6.1} shift {:6.1} history {:3.0} \
             lines {} rowsLen {}",
            probe.renderer.layout.rows,
            probe.renderer.content_origin(),
            probe.renderer.feed_anchor_shift(),
            probe.renderer.scroll_shift,
            probe.renderer.scrollback_lines(),
            probe.renderer.applied_scroll_lines,
            probe.renderer.rows.len(),
        );
        println!(
            "             row0.y {:.1} tracked.y {:?} focus {} hidden {}",
            probe.renderer.rows.first().map_or(0.0, |r| f64::from(r.y)),
            probe
                .renderer
                .rows
                .iter()
                .rfind(|r| r.block == probe.tracked_block)
                .map(|r| r.y),
            probe.renderer.overlay_has_focus(),
            probe.renderer.rows.iter().filter(|r| r.packed & row_flags::FOLD_ALPHA_MASK == 0).count(),
        );
    };
    dump(&probe, "before find");
    let now = probe.now;
    probe.renderer.toggle_overlay(overlay::Kind::Find, now);
    probe.frames(30);
    probe.command("1", 1);
    probe.check("opening and closing find");
}

/// Output arriving while the user is **scrolled back** must not move what they are
/// reading — by a jerk or by a slide. `follow_history` exists to hold that content
/// perfectly still, and §2's lift is a live-bottom behaviour.
///
/// Measured: the displacement here already comes out as zero on its own, because the
/// viewport moves by exactly what history gained and the two cancel inside
/// `content_origin`. The guard on the arming is belt to that brace — this test pins the
/// behaviour the user cares about, not the guard.
///
/// **Not by way of `follow_history`, which has no production caller**: DOC-06's census
/// reproduces on today's tree — the definition (`scroll.rs:256`), its own two tests, one
/// sibling doc comment and the comments here are all of it (backlog R0x-04). The
/// sentence above used to name it as the mechanism; it is not one.
#[test]
fn output_while_scrolled_back_never_moves_the_page() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    let rows = probe.rows();
    probe.burst(rows * 3);

    // Back into history, well clear of the live bottom.
    let now = probe.now;
    probe.renderer.scroll_drag(12.0, now);
    probe.frames(20);
    assert!(
        !probe.renderer.scroll.is_at_bottom(),
        "the view never left the bottom"
    );
    probe.reanchor();
    let anchored_at = probe.renderer.absolute_line_y(probe.tracked);

    for (command, lines) in [("1", 1), ("2", 3)] {
        probe.command(command, lines);
    }

    let moved = (probe.renderer.absolute_line_y(probe.tracked) - anchored_at).abs()
        / probe.renderer.layout.cell_h;
    assert!(
        moved < 0.02,
        "output moved the page being read by {moved:.2} cells"
    );
    probe.check_tight("output while scrolled back");
}

/// A history suggestion is shell state drawn in the dock, and long ones wrap the
/// editor across rows: the live input span grows, the anchor gives rows up, and the
/// feed moves without a single line of output arriving.
#[test]
fn suggestions_long_and_short_never_jump() {
    let Some(mut probe) = FeedProbe::new(1400.0, 1600.0) else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    // The prelude's own arrival is not what this scenario is about.
    probe.burst(6);

    probe.emit(b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07");
    for typed in ["g", "gi", "git c", "git commit --amend --no-edit --allow-empty"] {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(
            format!("\x1b]7784;buf;{};{typed}\x07", typed.chars().count()).as_bytes(),
        );
        bytes.extend_from_slice(b"\r\x1b[K");
        bytes.extend_from_slice(typed.as_bytes());
        probe.emit(&bytes);
    }
    // The loose ceiling, not the strict one: a suggestion long enough to wrap puts the
    // editor on a second row, so the feed genuinely moves two rows and its curve peaks
    // where a two-row lift peaks. `scroll::the_lift_stays_under_a_row_per_frame_up_to_
    // its_limit` is what bounds that; here the question is only whether anything moves
    // that the lift did not produce.
    probe.check("typing with suggestions");
}

impl Renderer {
    /// Where an absolute line of the buffer sits on screen, device pixels.
    ///
    /// The one quantity a "does the feed move smoothly" question is actually about: a
    /// line's y is its distance from the first visible line, plus the two offsets the
    /// renderer adds to every row — the scroll animator's sub-line shift (which
    /// carries §2's feed lift) and the sparse-screen bottom anchor. A frame-to-frame
    /// jump in this is content teleporting, whatever produced it.
    fn absolute_line_y(&self, line: f64) -> f64 {
        let visible_index = line - self.scrollback_lines() + self.applied_scroll_lines as f64;
        visible_index * self.layout.cell_h
            + self.scroll_shift
            + f64::from(self.feed_anchor_shift())
    }
}

/// §1.2: "Cap concurrency at 8 live cells."
///
/// Not one: with a single slot every keystroke cut the previous glyph's entrance off
/// mid-flight, and two variants were unreachable by construction — `Heat`'s warmth
/// "decays along the line, so the line carries its own recency gradient", and
/// `Extrude`'s "overlapping instances stack into a smooth extrusion". Both are made
/// of several live entrances at once.
#[test]
fn eight_typed_glyphs_animate_at_once() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(b"\x1b]133;A\x07", 0);
    renderer.motion.keypress = variants::Keypress::Extrude;
    renderer.session = Some(session);

    let type_out = |renderer: &mut Renderer, text: &str| {
        let report =
            format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes();
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(&report, 0);
        renderer.diff_dock_text();
    };

    // A word, one key at a time.
    for n in 1..="cargo".len() {
        type_out(&mut renderer, &"cargo"[..n]);
    }
    let live: Vec<usize> = renderer.dock_typed.iter().map(|(at, _)| *at).collect();
    assert_eq!(
        live,
        vec![0, 1, 2, 3, 4],
        "each key cancelled the entrance before it"
    );

    // Past the cap the oldest is dropped, never the newest — a key must land at the
    // head of the queue whatever else is still in flight.
    for n in 6..="cargo build".len() {
        type_out(&mut renderer, &"cargo build"[..n]);
    }
    assert_eq!(renderer.dock_typed.len(), MAX_LIVE_KEYPRESS);
    assert_eq!(
        renderer.dock_typed.last().map(|(at, _)| *at),
        Some("cargo build".len() - 1)
    );

    // Typing into the middle moves the characters after the caret along, and an
    // entrance belongs to its character rather than to the offset it started at.
    let before: Vec<usize> = renderer.dock_typed.iter().map(|(at, _)| *at).collect();
    type_out(&mut renderer, "cargoX build");
    let after: Vec<usize> = renderer.dock_typed.iter().map(|(at, _)| *at).collect();
    // The oldest is dropped to make room, everything at or past the caret shifts by
    // one, and the new character goes on the end.
    let mut expected: Vec<usize> = before[1..]
        .iter()
        .map(|at| if *at >= 5 { at + 1 } else { *at })
        .collect();
    expected.push(5);
    assert_eq!(after, expected, "a live entrance did not follow its glyph");
}

/// §6: one character arriving is a keypress and echoes; a run arriving is a paste
/// and does not; and a space never echoes, because a blank duplicate expanding out
/// of nothing is a flicker with no glyph in it.
#[test]
fn only_a_keystroke_echoes() {
    let echo = |variant: variants::Keypress, before: &str, after: &str| {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            return None;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            return None;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            return None;
        };
        let report = |text: &str| {
            format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes()
        };
        session.term_mut().advance(b"\x1b]133;A\x07", 0);
        session.term_mut().advance(&report(before), 0);
        renderer.motion.keypress = variant;
        renderer.session = Some(session);
        renderer.diff_dock_text();
        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(&report(after), 0);
        renderer.diff_dock_text();
        let typed: Vec<usize> = renderer.dock_typed.iter().map(|(at, _)| *at).collect();
        Some((renderer.dock_echo, typed))
    };

    let Some(one) = echo(variants::Keypress::Rise, "ec", "ech") else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    // Eight of the nine animate the glyph itself, so the entrance is what is armed.
    assert_eq!(
        one,
        (None, vec![2]),
        "a typed character must take §4's entrance"
    );

    // `Echo` is the one that animates a *duplicate* and leaves the glyph alone, §6
    // being explicit that the character lands in the same frame as the key.
    assert_eq!(
        echo(variants::Keypress::Echo, "ec", "ech").unwrap(),
        (Some('h'), vec![])
    );

    // Inserted into the middle, not only appended: `ec|h|o`.
    assert_eq!(
        echo(variants::Keypress::Rise, "eco", "echo").unwrap().1,
        vec![2]
    );

    let none = (None, Vec::new());
    assert_eq!(
        echo(variants::Keypress::Echo, "echo", "echo ").unwrap(),
        none,
        "a space has no glyph to echo"
    );
    assert_eq!(
        echo(variants::Keypress::Rise, "", "cargo build").unwrap(),
        none,
        "a paste is not a keypress"
    );
    assert_eq!(
        echo(variants::Keypress::Rise, "echo hi", "echo h").unwrap(),
        none,
        "a deletion is not a keypress"
    );
    assert_eq!(
        echo(variants::Keypress::Off, "ec", "ech").unwrap(),
        none,
        "`off` animates nothing at all"
    );
}

/// The other half of the decay: that the characters the diff found actually reach
/// the pool, at the dock's own coordinates and carrying their own glyphs.
///
/// `only_an_edit_scatters_characters_not_a_line_being_replaced` covers *which*
/// characters. This covers what happens to them, which is the half that could not be
/// confirmed by eye — a 400 ms effect cannot be caught by a screenshot taken seconds
/// later, and the window cannot be typed into while it is being photographed.
#[test]
fn a_deleted_character_reaches_the_decay_pool_at_the_docks_own_pen() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let report =
        |text: &str| format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes();
    session.term_mut().advance(b"\x1b]133;A\x07", 0);
    session.term_mut().advance(&report("echo hi"), 0);
    renderer.session = Some(session);
    // Production never draws between a model change and a row rebuild — `poll_session`
    // does both — and C2's staleness assert in `draw_input_dock` now says so out loud.
    // These tests advance the `Term` directly, so they have to do the rebuild the pump
    // would have done; without it the row buffer really is stale and the assert is
    // right to complain.
    renderer.refresh_row_infos();
    renderer.diff_dock_text();
    assert!(
        renderer.dock_is_input(),
        "the dock is not the input surface"
    );

    // One Backspace.
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(&report("echo h"), 0);
    renderer.diff_dock_text();
    assert_eq!(renderer.dock_removed, vec![('i', 6.0)]);
    renderer.input_decay.arm(1.0);
    // Set explicitly, not inherited. `Renderer::new` reads the settings file, so a
    // developer who has turned decay off in the app made this test fail on their
    // machine and nowhere else.
    renderer.flags_mask |= fx::DECAY;
    renderer.motion_enabled = true;

    // Draw the dock, which is where the scatter is spawned from — it needs the pen
    // and the face the character was actually drawn with.
    let before = renderer.decay.particles().len();
    let atlas = Rc::clone(&renderer.atlas_handle.atlas);
    {
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 1.0);
    }
    let spawned = &renderer.decay.particles()[before..];
    assert!(
        !spawned.is_empty(),
        "the deleted character scattered nothing"
    );
    assert!(
        renderer.dock_removed.is_empty(),
        "the removal was not spent, so it would scatter again next repaint"
    );

    let geometry = renderer.dock_geometry.expect("the dock drew no geometry");
    // Where the `i` of `echo hi` stood: seven characters along the run.
    let expected = geometry.text_x + 6.0 * geometry.cell;
    let (lo, hi) = (expected - geometry.cell, expected + 2.0 * geometry.cell);
    for particle in spawned {
        let x = f64::from(particle.origin[0]);
        assert!(
            x >= lo && x <= hi,
            "a fragment landed at {x}, outside the character's own cell ({lo}..{hi})"
        );
        assert!(
            f64::from(particle.origin[1]) >= geometry.row_top - geometry.row_h,
            "a fragment landed above the dock's row"
        );
    }
    assert!(
        spawned.iter().any(|p| p.glyph != 0),
        "no fragment carried the glyph — the ghost would be untextured"
    );

    // And the pool was told to keep drawing for as long as they live.
    assert!(
        renderer.decay.live_until > 1.0,
        "the pool was not kept alive"
    );
}

/// A measurement, not an assertion: does §4's Keypress ever fire in a real TUI?
///
/// `note_typed_cells` and the uniform both refuse whenever `applied_scroll_lines != 0`,
/// because the run is recorded in live rows and the shader compares a view row. §5's
/// sparse anchor makes that offset non-zero at the live bottom, so the question is
/// empirical: how often is it zero while a program that draws its own prompt is up?
#[test]
#[ignore = "spawns a real program; a probe, not an assertion"]
fn does_the_keypress_animation_ever_fire_in_a_tui() {
    // SAFETY: single-threaded test process, set before the renderer reads it.
    unsafe { std::env::set_var("MT_INPUT", "claude\\n") };
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1600.0, 1300.0, 2.0);
    renderer.flags_mask |= fx::DECAY;
    renderer.motion_enabled = true;
    let epoch = std::time::Instant::now();
    renderer.start_session_in(None);
    let pump = |renderer: &mut Renderer, seconds: f64| {
        let start = std::time::Instant::now();
        while start.elapsed().as_secs_f64() < seconds {
            let now = epoch.elapsed().as_secs_f64();
            renderer.poll_session(now);
            renderer.prepare_frame(now, 1.0 / 60.0);
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    };
    pump(&mut renderer, 12.0);

    // **Both arms sample identically.** The run is cleared by `prepare_frame` once the
    // keypress animation's own duration has elapsed, so "is it set 300 ms later" asks a
    // different question from "did it ever get set" — the first version of this probe
    // compared one arm against the other and reported a difference that was the
    // sampling, not the feature.
    let mut sample = |renderer: &mut Renderer, byte: u8, force_zero: bool| -> (bool, usize) {
        renderer.typed_run = None;
        renderer.send_input(&[byte], epoch.elapsed().as_secs_f64(), false);
        let start = std::time::Instant::now();
        let mut seen = false;
        let mut offset = renderer.applied_scroll_lines;
        while start.elapsed().as_secs_f64() < 0.30 {
            let now = epoch.elapsed().as_secs_f64();
            if force_zero {
                renderer.applied_scroll_lines = 0;
            }
            offset = renderer.applied_scroll_lines;
            renderer.poll_session(now);
            seen |= renderer.typed_run.is_some();
            renderer.prepare_frame(now, 1.0 / 60.0);
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        (seen, offset)
    };

    let mut fired = 0;
    let mut offsets = Vec::new();
    for byte in b"abcde" {
        let (seen, offset) = sample(&mut renderer, *byte, false);
        offsets.push(offset);
        fired += usize::from(seen);
    }
    eprintln!("KEYPRESS fired on {fired} of 5 keystrokes; applied_scroll_lines {offsets:?}");

    let mut forced = 0;
    for byte in b"fghij" {
        let (seen, _) = sample(&mut renderer, *byte, true);
        forced += usize::from(seen);
    }
    eprintln!("KEYPRESS with the offset forced to zero: fired on {forced} of 5");
    eprintln!(
        "KEYPRESS dock_is_input={} alt={}",
        renderer.dock_is_input(),
        renderer.alt_screen()
    );
    renderer.send_input(b"\x03\x03\x04", epoch.elapsed().as_secs_f64(), false);
    pump(&mut renderer, 0.5);
}

/// The 2026-08-16 report, as the three things that were wrong with it.
///
/// A program drawing its own prompt rewrites its whole frame on every keystroke, so one
/// Backspace batch blanks the caret's cell *and* whatever else the redraw moved; the
/// permit went to `deletions[0]`, so an erase higher up the screen took it. The row was
/// then looked up in the viewport's index with the *model's* number, which §5's sparse
/// anchor puts one or two rows out. And the burst was frozen on the glass while §2's
/// lift kept sliding the rows under it.
#[test]
fn a_burst_takes_the_carets_row_and_then_rides_the_feed() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);
    // As the dock test above: set explicitly rather than inherited from the developer's
    // own settings file.
    renderer.flags_mask |= fx::DECAY;
    renderer.motion_enabled = true;

    let term = renderer.session.as_mut().unwrap().term_mut();
    term.advance(b"\x1b[3;1Habcd\x1b[6;1Hwxyz", 0);
    // One batch that erases a cell on each line: the footer first, exactly as an Ink
    // frame written top-down reaches the parser, and the caret's own cell second. It
    // ends parked on row 2, which is what a Backspace leaves behind. The batch has to be
    // opened and closed by hand — `advance` is not a batch boundary, `Session::pump` is,
    // and a deletion only becomes one at `finish_batch`.
    term.state.screen.begin_batch();
    term.advance(b"\x1b[6;2H\x1b[X\x1b[3;4H\x1b[X", 0);
    term.state.screen.finish_batch();
    assert!(
        renderer.session.as_ref().unwrap().deletions().len() >= 2,
        "the setup produced no competing deletion, so the gate is untested"
    );
    assert_eq!(
        renderer.session.as_ref().unwrap().cursor().1,
        2,
        "the caret is not on the row the delete is supposed to belong to"
    );
    renderer.refresh_row_infos();
    // §5's sparse anchor hands part of its gap to history, which is view offset with the
    // view still at the live bottom — measured at 1 or 2 under `claude` for most of a
    // session. The model's row 2 is therefore drawn as view row 4, and the caret has
    // always mapped through `cursor_view_row` to find that out.
    const FILL: usize = 2;
    renderer.applied_scroll_lines = FILL;
    renderer.input_decay.arm(1.0);
    renderer.poll_session(1.0);

    let ghost = renderer
        .decay
        .particles()
        .iter()
        .find(|p| p.glyph != 0)
        .copied()
        .expect("the deleted character scattered nothing");
    let baseline = renderer.layout.baseline;
    let row_y = |renderer: &Renderer, r: usize| f64::from(renderer.rows[r].y);
    let drawn = |renderer: &Renderer, ghost: &crate::Particle| {
        f64::from(ghost.origin[1])
            + f64::from(renderer.decay.feed_shift(renderer.feed_origin()))
    };
    // The caret's row, in the space the rows are indexed in.
    let expected = 2 + FILL;
    assert!(
        (drawn(&renderer, &ghost) - (row_y(&renderer, expected) + baseline)).abs() < 0.5,
        "the burst landed at {}: view row {expected}'s baseline is {}, the unmapped \
         row 2's is {} and the competing row's is {}",
        drawn(&renderer, &ghost),
        row_y(&renderer, expected) + baseline,
        row_y(&renderer, 2) + baseline,
        row_y(&renderer, 5 + FILL) + baseline
    );

    // Now §2's lift, as `apply_scroll`'s cheap path applies it: one number on every row,
    // and the same number in the feed's origin.
    let delta = -renderer.layout.cell_h * 1.5;
    renderer.scroll_shift += delta;
    for row in &mut renderer.rows {
        row.y += delta as f32;
    }
    assert!(
        (drawn(&renderer, &ghost) - (row_y(&renderer, expected) + baseline)).abs() < 0.5,
        "the feed moved {delta} and the burst stayed at {} while its row went to {}",
        drawn(&renderer, &ghost),
        row_y(&renderer, expected) + baseline
    );
}

/// `zle-line-finish` clears the reported buffer before preexec emits OSC 133 C. The
/// two writes may reach different parser pumps, so the empty report alone must never
/// be mistaken for Backspace: its particles would sit behind the placeholder and
/// make the first few letters look overprinted when the next frame is drawn.
#[test]
fn accepting_a_short_command_cannot_decay_into_the_placeholder() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    let report =
        |text: &str| format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes();
    session.term_mut().advance(b"\x1b]133;A\x07", 0);
    session.term_mut().advance(&report("git"), 0);
    renderer.session = Some(session);
    // Production never draws between a model change and a row rebuild — `poll_session`
    // does both — and C2's staleness assert in `draw_input_dock` now says so out loud.
    // These tests advance the `Term` directly, so they have to do the rebuild the pump
    // would have done; without it the row buffer really is stale and the assert is
    // right to complain.
    renderer.refresh_row_infos();
    renderer.diff_dock_text();

    // This is the real race: the line-finish report is drawable before C arrives.
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(&report(""), 0);
    renderer.diff_dock_text();
    assert_eq!(
        renderer.dock_removed.len(),
        3,
        "the setup did not see the clear"
    );

    let before = renderer.decay.particles().len();
    let atlas = Rc::clone(&renderer.atlas_handle.atlas);
    {
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 1.0);
    }
    assert_eq!(
        renderer.decay.particles().len(),
        before,
        "Enter spawned input Decay without a physical deletion key"
    );
    assert!(
        renderer.dock_removed.is_empty(),
        "the rejected clear stayed pending"
    );
}

/// The decay is driven by what left the *buffer*, not by cells changing on screen —
/// the shell's echo of this line is hidden, so there are no visible cells to come
/// apart. And it is gated: past a handful of characters the line was not edited, it
/// was replaced.
#[test]
fn only_an_edit_scatters_characters_not_a_line_being_replaced() {
    let removed = |before: &str, after: &str| {
        let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
            return None;
        };
        let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
            return None;
        };
        renderer.resize(1200.0, 700.0, 2.0);
        let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
            return None;
        };
        let report = |text: &str| {
            format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes()
        };
        session.term_mut().advance(b"\x1b]133;A\x07", 0);
        session.term_mut().advance(&report(before), 0);
        renderer.session = Some(session);
        renderer.diff_dock_text();

        renderer
            .session
            .as_mut()
            .unwrap()
            .term_mut()
            .advance(&report(after), 0);
        renderer.diff_dock_text();
        Some(renderer.dock_removed.clone())
    };

    let Some(one) = removed("echo hi", "echo h") else {
        eprintln!("no Metal device or no shell; skipping");
        return;
    };
    assert_eq!(one, vec![('i', 6.0)], "one Backspace scatters one character");

    // `Ctrl+W` over a short word is still an edit.
    assert_eq!(
        removed("echo hi", "echo ").unwrap(),
        vec![('h', 5.0), ('i', 6.0)]
    );

    // `↑` through history replaces the line. Detonating a recalled command into
    // particles is noise, and noise proportional to how long that command was.
    assert!(
        removed("echo hi", "cargo build --release --workspace")
            .unwrap()
            .is_empty(),
        "a recalled command was blown apart"
    );
    assert!(
        removed("cargo build --release --workspace", "")
            .unwrap()
            .is_empty(),
        "a killed line was blown apart"
    );

    // Typing removes nothing.
    assert!(removed("echo h", "echo hi").unwrap().is_empty());
}

/// bash and fish report no buffer, so there is nothing to draw and no honest way to
/// find the input on screen. Metalterm is a plain terminal for them rather than a
/// terminal guessing where their prompt ended.
#[test]
fn a_shell_that_reports_nothing_gets_no_dock() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 40,
        rows: 5,
        width_px: 320,
        height_px: 80,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi", 0);
    assert!(!dock_owns_input(&session, session.semantic_phase()));
    assert_eq!(dock_command(&session), ("", 0, ""));
}

/// A powerline prompt is several rows tall and every one of them is the shell's own
/// chrome — the dock replaces all of it, so all of it has to be hidden.
#[test]
fn live_prompt_rows_span_a_multi_line_prompt() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 40,
        rows: 5,
        width_px: 320,
        height_px: 80,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(b"\x1b]133;A\x07", 100);
    session
        .term_mut()
        .advance(b"user@host ~/src\r\n> \x1b]133;B\x07echo", 110);
    assert_eq!(
        live_prompt_rows(&session, SemanticPhase::Input),
        Some((0, 1))
    );
}

/// ZLE completion writes candidate rows without starting a new semantic command
/// block. If they scroll, the old prompt anchor leaves the viewport before ZLE
/// redraws the editor. The redraw's cursor row must still be hidden, while the
/// candidate rows above it remain available to the grid.
#[test]
fn live_prompt_rows_fall_back_to_the_cursor_after_completion_scrolls() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 40,
        rows: 3,
        width_px: 320,
        height_px: 48,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(
        b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]7784;buf;6;git st\x07git st",
        100,
    );
    session.term_mut().advance(
        b"\r\nstash       status      stripspace\r\nmore candidates\r\n$ git st",
        110,
    );

    let prompt_line = session
        .command_blocks()
        .next_back()
        .unwrap()
        .prompt_start
        .line;
    assert_eq!(
        session.viewport_row(prompt_line),
        None,
        "the setup did not scroll"
    );
    let cursor_row = session.viewport_row(session.cursor_line()).unwrap();
    assert_eq!(
        live_prompt_rows(&session, SemanticPhase::Input),
        Some((cursor_row, cursor_row))
    );
}

/// A completion list is terminal content even after ZLE restores the caret to the
/// prompt. Cursor-based anchoring alone shifted these rows into the dock on a fresh,
/// otherwise empty screen; a full screen happened to work because scrollback had
/// already disabled sparse anchoring.
#[test]
fn sparse_feed_counts_completion_rows_below_the_restored_cursor() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 80,
        rows: 8,
        width_px: 640,
        height_px: 128,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07$ \x1b]133;B\x07ls", 100);
    let anchor_before = feed_anchor_rows(&session);
    assert_eq!(anchor_before, Some(1));
    session.term_mut().advance(
        b"\r\nls  lsbom  lsm  lsof\r\nlsappinfo  lskg  lsmp\x1b[2A\r$ ls",
        110,
    );

    assert_eq!(
        session.cursor().1,
        0,
        "the setup did not restore the ZLE cursor"
    );
    assert_eq!(session.content_rows(), 3);
    assert_eq!(feed_used_rows(&session), 3);
    assert_ne!(feed_anchor_rows(&session), anchor_before);

    // Once ZLE removes the menu, the cached height contracts as well; otherwise
    // fixing the overlap would leave an empty two-row gap above the dock.
    session.term_mut().advance(b"\x1b[2J\x1b[H$ ls", 120);
    assert_eq!(session.content_rows(), 1);
    assert_eq!(feed_used_rows(&session), 1);
    assert_eq!(feed_anchor_rows(&session), anchor_before);
}

/// A menu taller than the window scrolls lines into history, and ZLE then erases it
/// and redraws a one-line prompt. That history is not the session filling the screen:
/// §5 still wants the nearly-empty screen on the dock. Anchoring keyed off an empty
/// scrollback retired itself permanently at the first such scroll, and every prompt
/// after it floated at the top of an otherwise empty window.
#[test]
fn history_from_a_transient_menu_does_not_retire_bottom_anchoring() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 40,
        rows: 4,
        width_px: 320,
        height_px: 64,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session
        .term_mut()
        .advance(b"\x1b]133;A\x07$ \x1b]133;B\x07ls", 100);
    assert_eq!(feed_anchor_rows(&session), Some(1));

    session
        .term_mut()
        .advance(b"\r\nalpha\r\nbravo\r\ncharlie\r\ndelta", 110);
    assert!(
        session.scrollback_len() > 0,
        "the setup did not scroll anything into history"
    );

    // The same two bytes `clear` sends, which is the other way a session with history
    // ends up with one line on screen: it anchors too, and deliberately — §5 is about
    // what is on screen now, not about what the session has been through.
    session.term_mut().advance(b"\x1b[2J\x1b[H$ ", 120);
    assert_eq!(session.content_rows(), 1);
    assert_eq!(
        feed_anchor_rows(&session),
        Some(1),
        "the menu's history left the feed floating at the top for good"
    );

    // Scrolling back does not retire it either — `Renderer::feed_anchor_shift` spends
    // the gap against the gesture instead, so the feed stays put while the recovered
    // lines fill the space above it. The alternate screen owns the grid outright.
    session.scroll_view(1);
    assert_eq!(feed_anchor_rows(&session), Some(1));
    session.scroll_to_bottom();
    // No Session wrapper for set_mode; screen.rs is where it's defined, and this
    // test needs the raw mode flip that only the alternate-screen escape normally does.
    session
        .term_mut()
        .state
        .screen
        .set_mode(mt_core::ScreenMode::Alternate);
    assert_eq!(feed_anchor_rows(&session), None);
}

/// The Codex resize regression: a width change leaves a sparse primary screen over
/// deep, disconnected history. The bottom anchor's blank rows used to consume the
/// first part of every gesture, so the scroll position advanced while the content
/// stayed still and the top clip looked like a mask moving over it.
///
/// Every accepted trackpad step must move the picture immediately in both directions.
/// The anchor may change how model lines are selected, but it cannot turn a gesture
/// into an invisible dead zone.
#[test]
fn scrolling_after_a_width_resize_moves_content_not_the_clip_edge() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // History, then a cleared screen with one line on it: the state a tall completion
    // menu leaves behind.
    let mut setup = String::from("\x1b]133;A\x07$ \x1b]133;B\x07");
    for line in 0..usize::from(renderer.layout.rows) * 3 {
        setup.push_str(&format!("\r\nline {line}"));
    }
    setup.push_str("\x1b[2J\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07ok");
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    // Codex triggers the state by redrawing after a horizontal resize. The new
    // column count matters here because this is also the path that reflows history
    // and synchronises the renderer's fractional viewport with the model.
    renderer.set_live_resizing(true);
    renderer.resize(900.0, 700.0, 2.0);
    renderer.set_live_resizing(false);
    renderer.apply_scroll(1.0);

    let cell = renderer.layout.cell_h;
    let history = renderer.scrollback_lines();
    assert!(
        history > 2.0,
        "the setup produced no history to scroll into"
    );
    // The setup ends in `clear`, so the history behind the screen does not
    // automatically fill the anchor. That blank is the exact branch the real Codex
    // report reaches and the filled-history test below does not.
    let gap = f64::from(renderer.feed_anchor_shift());
    assert!(gap > 2.0 * cell, "the setup left no anchor gap to spend");

    const STEP: f64 = 0.25;
    let mut previous = renderer.content_origin();
    for direction in [STEP, -STEP] {
        for index in 0..16 {
            assert!(
                renderer.scroll_drag(direction, 1.0),
                "scroll was refused at {direction:+.2}, step {index}"
            );
            let origin = renderer.content_origin();
            let moved = origin - previous;
            let expected = direction * cell;
            assert!(
                (moved - expected).abs() < 1.0,
                "at {direction:+.2}, step {index}, the gesture moved but content moved \
                 {moved:.1}px instead of {expected:.1}px; the clip edge is moving over \
                 stationary text"
            );
            previous = origin;
        }
    }
    assert!(
        renderer.scroll.is_at_bottom(),
        "equal forward/backward gestures did not return to the live bottom"
    );
}

/// The other half of the anchor, which the test above no longer reaches: a sparse
/// screen whose scrollback is only a line or two keeps its gap, and a scroll back
/// through it has to *spend* that gap continuously rather than drop it in one frame.
///
/// This is the case §5 is actually about — a session that has barely started, where a
/// transient list once pushed a line into history — and switching the anchor off the
/// moment the view left the bottom threw the feed a whole window's height in a frame.
#[test]
fn a_shallow_scrollback_keeps_its_anchor_and_spends_it_smoothly() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // Just past a screenful, so a couple of lines are in history and the live screen
    // is still nearly empty after the clear.
    let mut setup = String::from("]133;A$ ]133;B");
    for line in 0..usize::from(renderer.layout.rows) + 2 {
        setup.push_str(&format!("
line {line}"));
    }
    setup.push_str("[2J[H]133;A$ ]133;Bok");
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    let cell = renderer.layout.cell_h;
    let history = renderer.scrollback_lines();
    assert!((1.0..8.0).contains(&history), "history was {history}, not shallow");
    let gap = f64::from(renderer.feed_anchor_shift());
    assert!(
        gap > 2.0 * cell,
        "a shallow scrollback lost §5's anchor entirely"
    );

    let live_y = |renderer: &Renderer| {
        let row = renderer
            .applied_scroll_lines
            .min(renderer.rows.len().saturating_sub(1));
        f64::from(renderer.rows[row].y)
    };
    const STEP: f64 = 0.25;
    let mut previous = live_y(&renderer);
    let mut moved_while_gapped = 0.0f64;
    for _ in 0..40 {
        let gap_before = f64::from(renderer.feed_anchor_shift());
        renderer.scroll.drag(STEP, history);
        renderer.apply_scroll(1.0);
        if renderer.grid_dirty {
            renderer.refresh_row_infos();
            renderer.grid_dirty = false;
        }
        let y = live_y(&renderer);
        assert!(
            (y - previous).abs() <= STEP * cell + 1.0,
            "the feed jumped {:.1} px in one {STEP}-line step",
            y - previous
        );
        if gap_before > STEP * cell {
            moved_while_gapped += (y - previous).abs();
        }
        previous = y;
    }
    assert!(
        moved_while_gapped < 1.0,
        "the feed drifted {moved_while_gapped:.1} px while the anchor still had gap to spend"
    );
}

/// The other branch of the anchor: a sparse live screen the history above it
/// **continues**, which is what a dismissed completion list leaves behind.
///
/// The shallow test above goes through `fill = 0` — its screen was cleared, so
/// `history_joins_screen` is false — which is exactly why it stayed green while this
/// was broken. Here the gap is filled from history, and the question is whether a
/// scroll through that region moves the content at all.
///
/// Measured on a recording before the fix: one glide moved the content 420 px and
/// then sixteen seconds of scrolling moved it not one sub-pixel, because `fill` was
/// derived from `history − position` and cancelled the gesture line for line.
///
/// Asserted as a property, not a mechanism: sweep the position from rest to the
/// ceiling and require the content's origin to rise every step, by about the step and
/// never by more than a row. That one shape catches both the dead zone (a step of
/// zero) and the ±1 truncation bounce (a step of a whole row, or a negative one).
///
/// Checked against the code it was written for: with `anchor_gap` and `scroll_drag`
/// both put back, this fails at position 13.25 — the `history − gap` boundary — with
/// the content moving −39 px on a +0.25-line step.
#[test]
fn scrolling_through_the_anchors_filled_gap_moves_the_content_every_step() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // Three screenfuls, so history is deep, and then an erase from row 3 downward —
    // ZLE's own way of taking a candidate list back. Row 0 survives, so the screen
    // stays joined to the history above it and the gap is offered to it.
    let mut setup = String::from("\x1b]133;A\x07$ \x1b]133;B\x07");
    for line in 0..usize::from(renderer.layout.rows) * 3 {
        setup.push_str(&format!("\r\nline {line}"));
    }
    setup.push_str("\x1b[3;1H\x1b[J");
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();
    // The fill's own arrival is a displacement of its own — the app applies it on the
    // frame the gap opens. Settle it before measuring, or the first step is measuring
    // that instead of the gesture.
    renderer.apply_scroll(0.0);

    let cell = renderer.layout.cell_h;
    assert!(
        renderer
            .session
            .as_ref()
            .is_some_and(mt_core::Session::history_joins_screen),
        "the setup cut the screen loose from history; this is the other test's branch"
    );
    let (blank, fill) = renderer.anchor_gap();
    assert!(
        fill > 4 && blank == 0.0,
        "expected a gap filled from history, got fill {fill} over {blank:.1} blank rows"
    );
    let max = renderer.max_scroll();
    assert!(
        max > 4.0,
        "history was {} lines and the fill took all but {max}",
        renderer.scrollback_lines()
    );

    // Through `scroll_drag`, which is what a finger reaches, and until it refuses the
    // gesture. That is the whole invariant: **a step the animator accepts is a step
    // the content takes.** Asserting against a ceiling this test computed itself would
    // prove nothing — the old code's dead zone begins exactly where the new ceiling
    // ends, so a sweep bounded by `max_scroll` walks right past it. Letting the
    // production path say when to stop is what puts the dead zone inside the loop.
    const STEP: f64 = 0.25;
    let mut previous = renderer.content_origin();
    let mut steps = 0;
    while renderer.scroll_drag(STEP, 1.0) {
        steps += 1;
        let origin = renderer.content_origin();
        let moved = origin - previous;
        assert!(
            (moved - STEP * cell).abs() < 1.0,
            "at position {:.2} the animator took a {STEP}-line step and the content \
             moved {moved:.1} px, not {:.1}: the scroll is being cancelled rather than \
             refused",
            renderer.scroll.position(),
            STEP * cell
        );
        previous = origin;
        assert!(steps < 4000, "the scroll never reached a ceiling");
    }
    assert!(
        (renderer.scroll.position() - max).abs() < STEP,
        "the gesture stopped at {:.2}, not at the {max}-line ceiling",
        renderer.scroll.position()
    );
    // The endpoint the ceiling exists to name: absolute line 0 on the first row.
    assert!(
        renderer.content_origin().abs() < 1.0,
        "at the ceiling the top of history sat {:.1} px off the top row",
        renderer.content_origin()
    );

    // A taller window is the other way the ceiling moves — more rows, a wider gap,
    // more of it filled from history — and it moves *down*, under a viewport already
    // standing at the old one. Nothing polls here, deliberately: `resize` has to leave
    // the scroll somewhere the wheel still works, without depending on a pump landing
    // between the two.
    renderer.resize(1200.0, 900.0, 2.0);
    let grown = renderer.max_scroll();
    assert!(
        renderer.scroll.position() <= grown + f64::EPSILON,
        "after growing the window the viewport sat at {:.2}, past the {grown:.2}-line \
         ceiling: the wheel has nothing left to move",
        renderer.scroll.position()
    );
    // The rewrap's own displacement is not the gesture's; settle it the way the next
    // frame does before asking what a step is worth.
    renderer.apply_scroll(2.0);
    let before = renderer.content_origin();
    assert!(
        renderer.scroll_drag(-STEP, 2.0),
        "scrolling back down after the resize was refused outright"
    );
    assert!(
        (renderer.content_origin() - before + STEP * renderer.layout.cell_h).abs() < 1.0,
        "after the resize a {STEP}-line step moved the content {:.1} px",
        renderer.content_origin() - before
    );
}

/// C2: the staleness measure must be able to say "stale", or it gates nothing.
///
/// The instrument's own positive control. A measure that always answers "fine" is
/// indistinguishable from a codebase with no defect, which is the failure this plan
/// keeps meeting — a reader returning `Default`, a probe skipping without a device, a
/// corpus that cannot go red. So this drives the buffer into the stale state on
/// purpose, checks it is reported, and checks a rebuild clears it.
#[test]
fn the_row_buffer_reports_itself_stale_when_dock_ownership_moves_under_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    eprintln!("mt-gpu: staleness probe running for real");

    session.term_mut().advance(
        b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]7784;buf;7;echo hi\x07echo hi",
        0,
    );
    renderer.session = Some(session);
    renderer.refresh_row_infos();
    let built = renderer.row_info_rebuilds_for_test();
    assert!(
        renderer.dock_is_input(),
        "the reported buffer should have made the dock the input surface"
    );
    assert!(!renderer.rows_are_stale(), "freshly built rows cannot be stale");

    // `7784;off` retires the report, so the dock stops owning input — and nothing has
    // rebuilt the rows, which is exactly the window af4e1af lived in.
    renderer
        .session
        .as_mut()
        .expect("no session")
        .term_mut()
        .advance(b"\x1b]7784;off\x07", 0);
    assert!(
        !renderer.dock_is_input(),
        "retiring the report should have taken input away from the dock"
    );
    assert!(
        renderer.rows_are_stale(),
        "ownership moved under the row buffer and the measure did not notice — it \
         cannot gate anything it cannot detect"
    );

    renderer.refresh_row_infos();
    assert!(!renderer.rows_are_stale(), "a rebuild must clear it");
    assert_eq!(
        renderer.row_info_rebuilds_for_test(),
        built + 1,
        "one rebuild, counted"
    );
}

/// `pin_input_card` must hide the live row's grid glyphs, not reposition them —
/// `draw_input_dock` is what draws the chrome copy now. Drives a real `Renderer` +
/// `Session` (the crate's own convention: `Session` has no mock mode), but advances the
/// `Term` directly rather than through the real pty — deterministic, and consistent
/// with how `mt-core`'s own OSC 133 tests work, instead of depending on the test
/// environment's default shell emitting semantic markers.
#[test]
fn pin_input_card_hides_the_live_row_instead_of_moving_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // The reported buffer is what makes the dock the input surface, so it is what
    // makes hiding the shell's own echo of it correct.
    session.term_mut().advance(
        b"\x1b]133;A\x07\xe2\x9d\xaf \x1b]7784;buf;7;echo hi\x07echo hi",
        0,
    );
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    let session = renderer.session.as_ref().expect("no session");
    let (first, last) =
        live_prompt_rows(session, session.semantic_phase()).expect("no live prompt found");
    for row in first..=last {
        assert_eq!(
            renderer.rows[usize::from(row)].packed & row_flags::FOLD_ALPHA_MASK,
            0,
            "row {row} of the live prompt still draws its grid glyphs"
        );
    }
}

/// The rows the shell's own echo occupies are pinned into the row buffer, and a
/// completion list moves them behind every trigger `poll_session` used to watch: ZLE
/// prints its candidates, the screen scrolls, and it redraws the editor some rows
/// higher — no semantic marker, no committed block, and scrollback has already turned
/// sparse anchoring off. The stale index then hid a candidate row while the shell's
/// redrawn input drew into the feed above the list, mirroring every keystroke until
/// the next command.
///
/// Drives a real zsh, because this is about what ZLE does to the screen: the whole
/// defect is that the terminal's own model never sees an event.
#[test]
fn a_completion_list_that_scrolls_repins_the_hidden_input_row() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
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

    let mut now = 0.0;
    // Polls until the shell has done what the step is waiting for, rather than for a
    // fixed time: the same wall clock covers a warm and a cold `compinit`.
    let settle = |renderer: &mut Renderer, now: &mut f64, until: &dyn Fn(&Renderer) -> bool| {
        for _ in 0..500 {
            *now += 0.01;
            renderer.poll_session(*now);
            if until(renderer) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    };
    let live = |renderer: &Renderer| {
        let session = renderer.session.as_ref()?;
        live_prompt_rows(session, session.semantic_phase())
    };
    let buffer = |renderer: &Renderer| {
        renderer
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
            .map_or(String::new(), |line| line.text().to_string())
    };

    if !settle(&mut renderer, &mut now, &|renderer| {
        live(renderer).is_some()
    }) {
        eprintln!("the shell never reported a prompt; skipping");
        return;
    }
    // `git` alone fills the screen, so the candidate list has to scroll it.
    renderer.send_input(b"git\r", now, false);
    settle(&mut renderer, &mut now, &|renderer| {
        live(renderer).is_some_and(|(_, last)| last + 1 == renderer.layout.rows)
    });
    renderer.send_input(b"git st", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        buffer(renderer) == "git st"
    }) {
        eprintln!("the shell never reported the typed prefix; skipping");
        return;
    }
    let Some(before) = live(&renderer) else {
        eprintln!("no live prompt to move; skipping");
        return;
    };

    renderer.send_input(b"\t", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        live(renderer).is_some_and(|span| span != before)
    }) {
        eprintln!("Tab produced no scrolling candidate list here; skipping");
        return;
    }

    // Backspace with the list open. The dock owns this deletion and draws its own
    // decay inside the card; the grid must draw none, because the character the shell
    // erased is under the dock and never had a glyph on screen.
    //
    // A deletion is stamped with the row it happened on, and ZLE rewrites the editor
    // and then scrolls the screen inside the same batch — so before `Screen` learned to
    // carry pending deletions through a scroll, this landed a burst of fragments some
    // rows above the dock, over the candidate list, on every keystroke until the list
    // closed. Asserted on where the particles *are*, which is what the report was.
    // Backspace with the list open. Whatever ZLE does with the key — here it leaves
    // menu selection and the buffer keeps every character — the *grid* must animate
    // nothing: the shell's echo of the line is hidden under the dock, and the list
    // rows it reflows are a redraw, not something the user deleted.
    //
    // Before this was fixed, exactly this sequence put **11 fragments 119 px above
    // the card**, over the candidate list, and did it again on every keystroke. Two
    // separate causes: a deletion still carrying the row it was recorded on before
    // the list scrolled the screen, and a permit — one per physical Backspace —
    // being spent by a list row that outlived the row filter.
    //
    // That the dock still animates its own deletions is checked by
    // `a_backspace_at_the_prompt_decays_inside_the_card`, which is the scenario where
    // a character really does leave the buffer.
    let (card_top, _) = renderer.layout.card_band();
    renderer.decay.clear();
    let before_buffer = buffer(&renderer);
    renderer.send_input(b"\x7f", now, true);
    for _ in 0..120 {
        now += 0.01;
        renderer.poll_session(now);
        renderer.prepare_frame_unpaced(now, 0.01);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let stray: Vec<f64> = renderer
        .decay
        .particles()
        .iter()
        .map(|particle| f64::from(particle.origin[1]))
        .filter(|&y| y < card_top)
        .collect();
    assert!(
        stray.is_empty(),
        "{} decay fragments spawned above the input card (card top {card_top:.0} px, \
         first at y {:.0}) after Backspace took the buffer from {before_buffer:?} to \
         {:?}: the grid is animating a deletion the dock owns",
        stray.len(),
        stray[0],
        buffer(&renderer)
    );

    let (first, last) = live(&renderer).expect("the live prompt went away");
    let hidden: Vec<u16> = (0..renderer.layout.rows)
        .filter(|&row| renderer.row_is_hidden(row))
        .collect();
    assert_eq!(
        hidden,
        (first..=last).collect::<Vec<_>>(),
        "the row buffer still hides the input's old rows: the redrawn input draws \
         over the feed and a candidate row went blank"
    );
}

/// The shell's own `clear` erases the screen and leaves history alone, so the prompt
/// and everything after it re-use lines the terminal has already reached — the
/// high-water line does not move for a whole screenful. The bottom anchor still gives
/// up a row for each row that arrives, so the feed genuinely lifts, and §2's animation
/// has to cover that or the rows already on screen step up with nothing in between.
/// ⌘K hid this by dropping the history, which put the high-water line back in play.
/// §7.1's burst governor is latched for the batch it measured, not eased back toward
/// 1.0 underneath the animation it is governing.
///
/// Every entrance that scales by it divides by it —
/// `alpha = (age − col·step·reveal) / (d·reveal)` — so a reveal that grows while `age`
/// grows drags the cell's own delay along with it. The recovery this replaced moved at
/// up to 3.42 per second against age's 1: enough to run a cell's alpha backwards,
/// which reads as a flicker rather than as compression.
///
/// The golden test that checks the sweep holds the reveal fixed across its sweep, so
/// it cannot see this; the value has to be watched across frames instead.
#[test]
fn the_burst_governor_holds_its_value_between_batches() {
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

    // What a screen-filling batch leaves behind: the clamp's floor.
    renderer.reveal_scale = 0.24;
    let mut now = 0.0;
    for _ in 0..60 {
        now += 1.0 / 60.0;
        renderer.prepare_frame_unpaced(now, 1.0 / 60.0);
    }
    assert!(
        (renderer.reveal_scale - 0.24).abs() < 1e-6,
        "the governor drifted to {} over a second of frames with no new batch",
        renderer.reveal_scale
    );
}

/// The other side of the ledger: Backspace at a plain prompt still comes apart, and
/// it comes apart **in the card**.
///
/// `poll_session` refuses a permit to every grid deletion while the dock is the input
/// surface, which is deliberately broader than the row filter it replaced — broad
/// enough that a later change could take the dock's own effect with it and leave the
/// completion-list test above perfectly green, since "no fragments above the card" is
/// satisfied by a build that spawns none anywhere. This is the test that would fail.
#[test]
fn a_backspace_at_the_prompt_decays_inside_the_card() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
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
    renderer.motion_enabled = true;
    renderer.motion.scale = 1.0;

    let mut now = 0.0;
    // Frames, not just pumps: the dock's burst is spawned by the chrome pass, so a
    // driver that only pumps sees the grid's and never the dock's.
    let settle = |renderer: &mut Renderer, now: &mut f64, until: &dyn Fn(&Renderer) -> bool| {
        for _ in 0..300 {
            *now += 0.01;
            renderer.poll_session(*now);
            renderer.prepare_frame_unpaced(*now, 0.01);
            if until(renderer) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    };
    let buffer = |renderer: &Renderer| {
        renderer
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
            .map_or(String::new(), |line| line.text().to_string())
    };

    if !settle(&mut renderer, &mut now, &|renderer| {
        renderer.dock_is_input()
    }) {
        eprintln!("the shell never reported a prompt; skipping");
        return;
    }
    renderer.send_input(b"abc", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| buffer(renderer) == "abc") {
        eprintln!("the shell never reported the typed line; skipping");
        return;
    }

    let (card_top, card_height) = renderer.layout.card_band();
    renderer.decay.clear();
    renderer.send_input(b"\x7f", now, true);
    assert!(
        settle(&mut renderer, &mut now, &|renderer| {
            !renderer.decay.particles().is_empty()
        }),
        "Backspace took the line from {:?} to {:?} and nothing came apart",
        "abc",
        buffer(&renderer)
    );
    let ys: Vec<f64> = renderer
        .decay
        .particles()
        .iter()
        .map(|particle| f64::from(particle.origin[1]))
        .collect();
    assert!(
        ys.iter().all(|&y| y >= card_top && y <= card_top + card_height),
        "{} fragments spawned outside the card band ({card_top:.0}..{:.0} px); the \
         first is at y {:.0}",
        ys.len(),
        card_top + card_height,
        ys[0]
    );
}

#[test]
fn output_after_a_shell_clear_still_animates_the_feed_lift() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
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
    let mut now = 0.0;
    // Real frames, not just pumps: §2's lift is armed once per frame, from how far the
    // content moved since the last one, because output is not the only thing that
    // displaces the buffer. A driver that only pumps never arms it.
    let settle = |renderer: &mut Renderer, now: &mut f64, until: &dyn Fn(&Renderer) -> bool| {
        for _ in 0..400 {
            *now += 0.01;
            renderer.poll_session(*now);
            renderer.prepare_frame_unpaced(*now, 0.01);
            if until(renderer) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    };
    let content_rows = |renderer: &Renderer| {
        renderer
            .session
            .as_ref()
            .map_or(0, |session| session.content_rows())
    };
    let high_line = |renderer: &Renderer| {
        renderer
            .session
            .as_ref()
            .map_or(0, |session| session.high_line())
    };

    if !settle(&mut renderer, &mut now, &|renderer| {
        content_rows(renderer) > 0
    }) {
        eprintln!("the shell never reached a prompt; skipping");
        return;
    }
    renderer.send_input(b"seq 1 200\r", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        renderer.scrollback_lines() > 20.0
    }) {
        eprintln!("the shell produced no scrollback in time; skipping");
        return;
    }
    renderer.send_input(b"clear\r", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        content_rows(renderer) == 1
    }) {
        eprintln!("`clear` did not leave a one-line screen; skipping");
        return;
    }

    // The frame path is what normally retires a feed; there are no frames here, so
    // finish it by hand and the reading below is this command's own lift.
    renderer.scroll.advance(10.0);
    assert_eq!(
        renderer.scroll.feed_offset(),
        0.0,
        "the feed did not settle"
    );
    let gap_before = renderer.feed_anchor_shift();
    let high_before = high_line(&renderer);

    renderer.send_input(b"echo one\r", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        content_rows(renderer) > 1
    }) {
        eprintln!("the shell printed nothing in time; skipping");
        return;
    }
    assert_eq!(
        high_line(&renderer),
        high_before,
        "the setup no longer re-uses lines below the high-water mark, so this test \
         is not exercising what it is about"
    );
    // Deliberately not asserted on the anchor giving rows up. It used to be the only
    // thing that moved the feed here, and the assertion stood in for the lift — but
    // the anchor is now bounded by the history behind it, so after a `clear` over a
    // real scrollback there is no gap to give up and the displacement comes from the
    // lines themselves. What has to hold either way is the last line: the feed moved,
    // and something animated it.
    let _ = gap_before;
    assert!(
        renderer.scroll.feed_offset() > 0.0,
        "the feed moved with no animation under it: the rows already on screen stepped"
    );
}

/// The design's Regrid rule: "Regrid must not lose scrollback or reflow position; the row
/// under the caret stays under the caret."
///
/// Font size is the Regrid row most likely to break that quietly: it rebuilds the
/// atlas, recomputes the layout and tells the child. Drives a real shell, because
/// scrollback only exists once something has scrolled.
///
/// Deliberately not asserted on the caret's *viewport row index*. A taller cell
/// leaves fewer rows in the same window, so a caret sitting on the last row of a full
/// screen must come up one — the index cannot be preserved and is not what §10 asks
/// for. What must not move is the *text* under the caret, which this reads from the
/// model directly.
///
/// **Nor on the caret's absolute line number, and that is the point of the long line
/// below.** A bigger cell narrows the grid as well as shortening it, so any logical
/// line above the caret that no longer fits costs an extra row — and every line under
/// it, the caret's included, is renumbered by exactly that. `TermState::resize` says
/// as much: it hands `remap_absolute_lines` an old cursor line and a new one as two
/// different numbers. An earlier version of this test asserted they were equal and
/// passed here only because nothing in this machine's session straddled the two
/// widths; on CI something did, and it failed `128 vs 127` on three runs running.
/// So the line is printed on purpose now: the renumbering is the covered case rather
/// than the environment's to supply, and what is asserted is the content.
#[test]
fn a_regrid_keeps_the_scrollback_and_the_line_under_the_caret() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    // Wide enough that the narrower grid must break it in two, narrow enough to sit
    // on one row now — the case the runner had and this machine did not. Printed
    // first, so it ends up well up in the scrollback rather than under the caret:
    // a line that rewraps *directly* above the caret leaves its tail there, and that
    // is the reflow working, not the invariant below breaking.
    let cols_before = renderer.layout.cols;
    let wide = usize::from(cols_before).saturating_sub(1);
    let wide_line = "w".repeat(wide);
    renderer.send_input(
        format!("printf '%s\\n' {wide_line}\r").as_bytes(),
        0.0,
        false,
    );

    /// The text of one viewport row, which is what a reflow would slide out from
    /// under the caret.
    fn row_text(renderer: &Renderer, row: u16) -> String {
        let term = renderer.session.as_ref().expect("no session").term();
        (0..renderer.layout.cols)
            .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    // Waited for on its own, before the scrollback is piled on top of it. Sending both
    // commands and only counting lines would leave a green run in which the long line
    // never arrived — and it is the whole reason this test is shaped this way. The
    // echo of the command carries the same run of `w`s, so the match is on the row
    // being that line and nothing else.
    let mut now = 0.0;
    let landed = |renderer: &Renderer| {
        (0..renderer.layout.rows).any(|row| row_text(renderer, row) == wide_line)
    };
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if landed(&renderer) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !landed(&renderer) {
        eprintln!("the shell did not print the long line in time; skipping");
        return;
    }

    renderer.send_input(b"printf 'line %s\\n' $(seq 1 120)\r", 0.0, false);
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if renderer.scrollback_lines() > 40.0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if renderer.scrollback_lines() <= 0.0 {
        eprintln!("the shell produced no scrollback in time; skipping");
        return;
    }
    /// Every logical line the viewport holds — the rows an autowrap split one across,
    /// joined back — each with the row it starts on.
    ///
    /// **The screen row is the wrong unit here, and CI is what settled that.** With
    /// the assertion written on rows this failed on the runner `"" vs "…:~ runner$"`:
    /// that machine's hostname is 61 characters, so its prompt is 72 columns — one row
    /// at 81 and two at 71. Nothing moved out from under the caret; the line it sits
    /// on was laid out in a new shape, which is what a rewrap is *for*.
    ///
    /// Nor is the caret's own position the unit. A line whose last cell is a blank and
    /// whose text ends exactly at the new width leaves the caret on the row *after*
    /// it, and the engines disagree about that: measured on the oracle stand, rio,
    /// alacritty and qwertty put the caret back at the line's end while wezterm and we
    /// leave it below (`oracle-divergences.md`, B7). A test of §10 must not be a
    /// hostage to which of those a shell's prompt happens to trigger.
    fn logical_lines(renderer: &Renderer) -> Vec<(String, u16)> {
        let (cols, rows) = (renderer.layout.cols, renderer.layout.rows);
        let term = renderer.session.as_ref().expect("no session").term();
        let mut out = Vec::new();
        let mut row = 0;
        while row < rows {
            let start = row;
            let mut text = String::new();
            loop {
                text.extend((0..cols).map(|col| term.cell(col, row).map_or(' ', |c| c.ch)));
                if !term.screen().is_wrapped(row) || row + 1 >= rows {
                    break;
                }
                row += 1;
            }
            out.push((text.trim_end().to_string(), start));
            row += 1;
        }
        out
    }

    /// The last two logical lines that hold anything, newest last — `line 120` and the
    /// prompt. This is what §10's "the row under the caret stays under the caret"
    /// amounts to once the row is dropped as the unit: the text at the bottom of the
    /// buffer, in the same order, still one logical line each.
    fn tail(renderer: &Renderer) -> Vec<String> {
        let lines = logical_lines(renderer);
        let mut tail: Vec<String> =
            lines.iter().filter(|(text, _)| !text.is_empty()).rev().take(2).cloned().map(|(text, _)| text).collect();
        tail.reverse();
        tail
    }

    /// Where the last non-empty logical line begins — the caret must not be dragged
    /// above it, which is what a reflow losing the cursor looks like.
    fn last_line_start(renderer: &Renderer) -> u16 {
        logical_lines(renderer)
            .iter()
            .filter(|(text, _)| !text.is_empty())
            .next_back()
            .map_or(0, |&(_, start)| start)
    }

    // The prompt back, before anything is read off the screen. The loop above releases
    // on a line count, which says nothing about the shell having finished — and the
    // output's own last line is `line 120`, so the prompt arriving is exactly the
    // moment something else takes that place. Measured, not supposed: under a
    // full-suite run this test failed `"❯" vs ""` once in seven, having snapshotted
    // the half-drawn bottom and then found the prompt on it.
    let prompt_back = |renderer: &Renderer| {
        tail(renderer).last().is_some_and(|line| line != "line 120")
    };
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if prompt_back(&renderer) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !prompt_back(&renderer) {
        eprintln!("the shell did not come back with a prompt in time; skipping");
        return;
    }

    let history = renderer.scrollback_lines();
    let bottom = tail(&renderer);
    let rows_before = renderer.layout.rows;

    // **Nothing is polled between here and the assertions, and that is load-bearing.**
    // The regrid is synchronous — `set_font_size` reshapes the model and signals the
    // child on the way through — so every reading below describes the rewrap and
    // nothing else. A poll here would re-open the window the wait above just closed:
    // the child is signalled `SIGWINCH` by this very call, and a shell that answers it
    // by redrawing its prompt would land that redraw in the middle of the measurement.
    renderer.set_font_size(13.0);

    assert!(
        renderer.layout.rows < rows_before,
        "the setup did not change the row count, so it is not testing a regrid"
    );
    assert!(
        wide > usize::from(renderer.layout.cols) && wide <= usize::from(cols_before),
        "the setup printed a {wide}-column line that fits both grids \
         ({cols_before} → {}), so nothing above the caret rewraps and the renumbering \
         this is here to survive never happens",
        renderer.layout.cols
    );
    assert!(
        renderer.scrollback_lines() >= history,
        "the regrid truncated scrollback: {history} lines before, {} after",
        renderer.scrollback_lines()
    );
    // The failure messages carry what a diagnosis needs: this went red on CI and was
    // unreproducible here for want of exactly these numbers.
    let context = format!(
        "shell {:?}, scrollback {:.0} → {:.0}, rows {rows_before} → {}, cols \
         {cols_before} → {}",
        std::env::var("SHELL").unwrap_or_default(),
        history,
        renderer.scrollback_lines(),
        renderer.layout.rows,
        renderer.layout.cols,
    );
    assert_eq!(
        tail(&renderer),
        bottom,
        "the regrid lost or reflowed the two lines at the bottom of the buffer — {context}"
    );
    assert!(
        renderer.cursor_cell().1 >= last_line_start(&renderer),
        "the regrid left the caret above the last line of the buffer — {context}"
    );
    assert!(
        renderer.cursor_cell().1 < renderer.layout.rows,
        "the caret was left outside the grid — {context}"
    );
}

/// **`font.family`'s fallback on the product path** (`R9b-05`).
///
/// `mt-atlas`'s own tests establish that `FontSet::preferred` falls through to the
/// design chain and that every printable character still packs ink. This one asks the
/// question the plan actually asks — *"do not fail to a blank grid"*
/// (`prod-readiness.md:1640`) — of the object that owns the grid: a name this machine
/// does not have must leave a terminal with the same layout it had, drawing the same
/// face it drew before, and not an empty one.
#[test]
fn a_family_the_machine_does_not_have_leaves_the_grid_drawing() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let (cols, rows) = (renderer.layout.cols, renderer.layout.rows);
    let resolved_before = renderer.atlas().font().family().to_string();
    assert!(cols > 0 && rows > 0, "the setup produced no grid to lose");

    renderer.set_font_family("NoSuchFontFamilyXYZ");

    assert_eq!(
        (renderer.layout.cols, renderer.layout.rows),
        (cols, rows),
        "an uninstalled family changed the grid's shape"
    );
    assert_eq!(
        renderer.atlas().font().family(),
        resolved_before,
        "an uninstalled family did not fall back to the face the design chain resolves"
    );
    assert!(
        renderer.atlas().font().glyph('M').is_some(),
        "the grid's face draws no 'M' — this is the blank grid"
    );
    // The request is kept even though it resolved elsewhere: the file holds what the
    // user typed, and the row must read back their text rather than silently correcting
    // it to a font they did not ask for.
    assert_eq!(renderer.font_family, "NoSuchFontFamilyXYZ");
}

/// **The fallback's worst moment is the first one** (`R9b-05`): a family that is not
/// installed sitting in the settings file at launch.
///
/// `Renderer::new` opens the atlas with `?`, so without the chain behind the name this
/// is not a blank grid — it is **no terminal at all**, which is the same failure one
/// notch worse. Driven through the settings store rather than by calling
/// `set_font_family`, because the store is the path a real launch takes and a test that
/// set the family by hand would not notice the field wired to the wrong key.
///
/// The store is a `thread_local` and libtest gives each test its own thread, so this
/// cannot reach a neighbouring test; a `Settings::default()` has no path, so its writes
/// go nowhere near the developer's own config.
#[test]
fn an_uninstalled_family_in_the_settings_file_still_opens_a_terminal() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    // The positive control: if a plain renderer cannot be built on this machine at all,
    // the assertion below would be measuring the harness rather than the fallback.
    crate::settings_store::replace_for_tests(mt_core::settings::Settings::default());
    let Ok(plain) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let design = plain.atlas().font().family().to_string();
    drop(plain);

    let mut settings = mt_core::settings::Settings::default();
    settings.set(
        mt_core::Field::FontFamily,
        &mt_core::Value::Text(String::from("NoSuchFontFamilyXYZ")),
    );
    crate::settings_store::replace_for_tests(settings);

    let renderer = Renderer::new(std::rc::Rc::clone(&ctx), 2.0)
        .expect("a settings file naming an uninstalled family stopped the terminal opening");
    assert_eq!(
        renderer.atlas().font().family(),
        design,
        "the launch did not fall back to the design chain"
    );
    assert!(
        renderer.atlas().font().glyph('M').is_some(),
        "the grid's face draws no 'M' — this is the blank grid"
    );
    assert_eq!(
        renderer.font_family, "NoSuchFontFamilyXYZ",
        "the launch corrected the user's file instead of falling back under it"
    );
}

/// **The atlas cache is keyed on the family, and this is what says so** (`R9b-05`).
///
/// `AtlasKey` was `(size, scale)` until `font.family` shipped. With the family left
/// out, `ctx.atlas` hands a terminal that has just changed family the **cached atlas
/// of the old one**: `set_font_family` runs to completion, every `mt-atlas` test of
/// `FontSet::preferred` still passes, and the setting silently does nothing. That is
/// the one failure here that no test below the renderer can see.
///
/// **`R7-02d-05`: it used to read `ctx.atlas_count() > atlases_before` as well, and
/// that half was an instrument fault.** `GpuContext` is **shared** across the tests in
/// a process, so if any earlier test had already opened a Helvetica atlas the count did
/// not move and this reddened — inside the gate, under load, and never on its own
/// (measured 11 green runs against 1 red). A gate step that fails by neighbour lands on
/// whichever session runs next. What the row actually needs is that the atlas the
/// renderer is **handed** is keyed on the family it asked for, and that is asserted
/// directly, three times, with no reference to the shared context's history: away from
/// the default, back to it, and to Helvetica again — the last of which is a **cache
/// hit**, so it is exactly the reading a count can never give.
#[test]
fn changing_the_family_opens_a_different_atlas_rather_than_the_cached_one() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let before = renderer.atlas().font().family().to_string();
    if before == "Helvetica" {
        eprintln!("the design chain already resolves to Helvetica; skipping");
        return;
    }
    // A real, installed family that is deliberately **not** in `FALLBACK_CHAIN`, so
    // resolving it can only have come from the request.
    renderer.set_font_family("Helvetica");

    assert_eq!(
        renderer.atlas().font().family(),
        "Helvetica",
        "the family changed but the atlas did not: {before} was handed back from the \
         cache, so `font.family` applied to nothing"
    );

    // And back: the original atlas is still keyed where it was, so returning is a
    // cache hit rather than a second 16 MB texture.
    renderer.set_font_family("");
    assert_eq!(renderer.atlas().font().family(), before);

    // And once more to Helvetica, which is the half the count could never say. With
    // the family out of `AtlasKey` this hands back whatever `(size, scale)` last
    // resolved to — `before` — so the assertion above and this one both fail on the
    // mutation `R9b-05` was filed for, and neither depends on how many atlases the
    // shared context happens to hold.
    renderer.set_font_family("Helvetica");
    assert_eq!(
        renderer.atlas().font().family(),
        "Helvetica",
        "returning to a family already cached handed back {before}: `AtlasKey` is not \
         keyed on the family"
    );
}

/// The user-visible bug, end to end through a real shell: narrowing the window used
/// to cut the right-hand end off every line and never give it back.
///
/// `a_regrid_keeps_the_scrollback_and_the_line_under_the_caret` covers a change in
/// the row count. This covers the column count, which is the one that rewraps.
#[test]
fn narrowing_the_window_rewraps_the_output_instead_of_cutting_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }

    // Long enough to need most of the width, so halving it must wrap.
    let width = usize::from(renderer.layout.cols).saturating_sub(12);
    let body = "=".repeat(width.saturating_sub(11));
    renderer.send_input(format!("printf 'HEAD{body}TAIL\\n'\r").as_bytes(), 0.0, false);

    /// Every visible row, joined — the cheapest way to ask "is this text still here".
    fn visible(renderer: &Renderer) -> String {
        let term = renderer.session.as_ref().expect("no session").term();
        (0..renderer.layout.rows)
            .map(|row| {
                (0..renderer.layout.cols)
                    .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
                    .collect::<String>()
            })
            .collect()
    }

    let mut now = 0.0;
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if visible(&renderer).contains("TAIL") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !visible(&renderer).contains("TAIL") {
        eprintln!("the shell produced no output in time; skipping");
        return;
    }
    let cols_before = renderer.layout.cols;

    // Halve the width. The line no longer fits, so it has to wrap rather than lose
    // its tail — which is exactly what the old `cols.min(self.cols)` copy destroyed.
    renderer.resize(600.0, 700.0, 2.0);
    renderer.poll_session(now + 0.1);
    assert!(
        renderer.layout.cols < cols_before,
        "the setup did not change the column count, so it is not testing a rewrap"
    );
    assert!(
        visible(&renderer).contains("TAIL"),
        "narrowing truncated the line instead of wrapping it"
    );

    // And back: the two halves rejoin on one row.
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.poll_session(now + 0.2);
    let term_cols = renderer.layout.cols;
    let rejoined = (0..renderer.layout.rows).any(|row| {
        let term = renderer.session.as_ref().expect("no session").term();
        let text: String = (0..term_cols)
            .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect();
        text.contains("HEAD") && text.contains("TAIL")
    });
    assert!(rejoined, "widening left the line split across two rows");
}

/// A drag has to rewrap as it goes, not once it ends.
///
/// The model reshape and the child's `SIGWINCH` are deliberately separable: the grid
/// follows the window every step so the text visibly flows, while the child is held
/// at its old geometry so a wide drag is not twenty prompt redraws. Running both
/// through one call coupled them, and the whole drag then looked frozen until
/// mouse-up.
#[test]
fn the_grid_follows_the_window_while_the_drag_is_still_going() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    let cols_before = renderer.session.as_ref().expect("no session").cols();

    renderer.set_live_resizing(true);
    renderer.resize(600.0, 700.0, 2.0);

    let cols_after = renderer.session.as_ref().expect("no session").cols();
    assert!(
        cols_after < cols_before,
        "the grid stayed at {cols_before} columns for the whole drag"
    );
    assert_eq!(
        cols_after, renderer.layout.cols,
        "the grid and the window disagree mid-drag"
    );
}

/// The regression the coalescing gate used to exist for.
///
/// Telling the shell about every distinct column count during a drag is one
/// `SIGWINCH` and one prompt redraw each. That used to stack twenty prompts: the grid
/// was truncated rather than rewrapped, which threw away the cursor's line, and the
/// shell then redrew below the copy still on screen. The rewrap is what actually
/// fixes it — this asserts so, because the gate is no longer there to hide it.
#[test]
fn a_wide_drag_does_not_duplicate_the_output_behind_it() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }

    fn occurrences(renderer: &Renderer, needle: &str) -> usize {
        let session = renderer.session.as_ref().expect("no session");
        let term = session.term();
        let (cols, rows) = (term.cols(), mt_core::GridSource::rows(session));
        (0..rows)
            .map(|row| {
                (0..cols)
                    .map(|col| term.cell(col, row).map_or(' ', |cell| cell.ch))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
            .matches(needle)
            .count()
    }

    renderer.send_input(b"printf 'ONLYONCE\\n'\r", 0.0, false);
    let mut now = 0.0;
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        if occurrences(&renderer, "ONLYONCE") > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if occurrences(&renderer, "ONLYONCE") == 0 {
        eprintln!("the shell produced no output in time; skipping");
        return;
    }
    // Keep polling past the first sighting: the command's echo lands before the line
    // it prints, and a count taken between the two is not the settled one.
    for _ in 0..60 {
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The echo of the command plus the line it printed. Anything past this is the
    // drag having duplicated something.
    let settled = occurrences(&renderer, "ONLYONCE");

    // A drag as the window actually delivers one: a distinct width every step.
    renderer.set_live_resizing(true);
    for step in 0..20 {
        renderer.resize(1200.0 - f64::from(step) * 24.0, 700.0, 2.0);
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    renderer.set_live_resizing(false);
    renderer.resize(1200.0 - 19.0 * 24.0, 700.0, 2.0);
    for _ in 0..60 {
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let seen = occurrences(&renderer, "ONLYONCE");
    assert!(
        seen <= settled,
        "the drag left {seen} copies of the output on screen, up from {settled}"
    );
}

#[test]
fn the_settle_eases_out_and_reports_settled_when_idle() {
    assert_eq!(settle_progress(None, 12.0), 1.0, "nothing settling is settled");
    assert_eq!(settle_progress(Some(1.0), 1.0), 0.0, "starts at the old layout");
    assert_eq!(settle_progress(Some(1.0), 1.0 + SETTLE_SECONDS), 1.0);
    assert_eq!(settle_progress(Some(1.0), 99.0), 1.0, "clamped past the end");
    // Cubic ease-out: half the time is well past half the distance.
    let half = settle_progress(Some(0.0), SETTLE_SECONDS / 2.0);
    assert!((0.8..0.9).contains(&half), "not an ease-out: {half}");
}

/// A drag rewraps at every column count, so stamping there would reset the animation
/// twenty times a second and leave the grid parked at the start of it — offset and
/// dim — until the mouse came up.
#[test]
fn a_drag_does_not_arm_the_settle_but_the_release_does() {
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

    renderer.set_live_resizing(true);
    renderer.resize(900.0, 700.0, 2.0);
    assert!(
        renderer.settle_start.is_none(),
        "a drag step armed the settle"
    );

    renderer.set_live_resizing(false);
    renderer.resize(600.0, 700.0, 2.0);
    assert!(
        renderer.settle_start.is_some(),
        "the release did not arm the settle"
    );
}

/// Mouse-up runs the final *unbounded* rewrap, so every cell on screen can change and
/// `rebuild_grid` rebuilds all of them. Staleness is per slot, though, and the release
/// only ever set `grid_dirty` — one bool, consumed by one frame. A drag long enough to
/// have drained the tracker therefore left the slots it had already filled holding
/// mid-drag content, with nothing that would ever ask them for the rest.
#[test]
fn the_release_of_a_drag_owes_the_rebuilt_grid_to_every_slot() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.rebuild_grid();
    // Where a drag of more than `FRAMES_IN_FLIGHT` frames leaves the tracker: every
    // slot has been given the grid as it stood a moment ago.
    let drain = |renderer: &mut Renderer| {
        for slot in 0..FRAMES_IN_FLIGHT {
            renderer.slot_dirty.clear(slot);
        }
    };
    drain(&mut renderer);

    renderer.set_live_resizing(true);
    renderer.resize(900.0, 700.0, 2.0);
    renderer.rebuild_grid();
    drain(&mut renderer);

    // The release, as `viewDidEndLiveResize` delivers it: no further size callback
    // follows it, so nothing else is going to mark anything.
    renderer.set_live_resizing(false);
    renderer.rebuild_grid();

    for slot in 0..FRAMES_IN_FLIGHT {
        assert_eq!(
            renderer.slot_dirty.work(slot),
            SlotWork::Everything,
            "slot {slot} was left holding the grid from before the release"
        );
    }
}

/// The animation is only worth anything if the old layout actually reaches the GPU:
/// a row that moved must report a different `prev_y`, and a cell that slid along its
/// line a different `prev_col`.
#[test]
fn the_old_layout_reaches_the_row_and_cell_buffers() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.set_font_size(11.5);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);

    let width = usize::from(renderer.layout.cols).saturating_sub(12);
    let body = "=".repeat(width.saturating_sub(11));
    renderer.send_input(format!("printf 'HEAD{body}TAIL\\n'\r").as_bytes(), 0.0, false);
    let mut now = 0.0;
    for _ in 0..600 {
        now += 0.01;
        renderer.poll_session(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
        if renderer.session.as_ref().is_some_and(|s| s.cursor_line() > 1) {
            break;
        }
    }

    // Halving the width wraps that line, so its tail moves down and left.
    renderer.resize(600.0, 700.0, 2.0);
    assert!(renderer.settle_start.is_some(), "no settle was armed");
    assert!(
        renderer.rows.iter().any(|row| row.prev_y != row.y),
        "every row claims it did not move"
    );
    assert!(
        renderer
            .settle
            .prev_col
            .iter()
            .enumerate()
            .any(|(at, &prev)| {
                prev != mt_core::screen::NO_PREV
                    && usize::from(prev) != at % usize::from(renderer.layout.cols)
            }),
        "no cell reports having changed column"
    );
    assert_eq!(renderer.uniforms().reflow_p, 0.0, "the settle starts at the old layout");
}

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
        renderer.session_start_dir(Some(&deep)),
        Some(deep.clone()),
        "`same` did not keep the directory it inherited"
    );

    set("home");
    assert_eq!(
        renderer.session_start_dir(Some(&deep)),
        home,
        "`home` did not ignore the inherited directory"
    );

    set("repo");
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
    assert!(dark.is_dark() && !light.is_dark(), "the two poles must actually differ");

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
    renderer.session.as_mut().unwrap().feed_bytes(b"\x1b[?2031h");
    clock += 1.0;
    renderer.poll_session(clock);
    assert!(
        renderer.session.as_ref().unwrap().color_scheme_report().is_some(),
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
    assert!(expected.0 > 0 && expected.1 > 0, "the layout has no cell size to push");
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
    assert_ne!(after, expected, "the font change did not move the cell — no delta to measure");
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
    renderer.session.as_mut().unwrap().feed_bytes(b"\x1b[?2048h");
    clock += 1.0;
    renderer.poll_session(clock);
    assert!(
        renderer.session.as_ref().unwrap().wants_in_band_size_reports(),
        "the mode did not reach the model — the rest of this test would measure nothing"
    );

    renderer.resize(760.0, 520.0, 2.0);
    let reported = renderer.reported_in_band_size.expect("a reshape must report in band");
    assert_eq!(
        reported,
        renderer.session.as_ref().unwrap().in_band_size(),
        "the reported geometry is not the one the model would describe"
    );
    assert!(reported.2 > 0 && reported.3 > 0, "the report carried no pixels");

    // The dedup: a reshape that lands on the same geometry is not a resize to narrate.
    renderer.resize(760.0, 520.0, 2.0);
    assert_eq!(renderer.reported_in_band_size, Some(reported));
}

/// `clipboard.osc52` reaches the thing it controls, which is the pasteboard route and
/// not the settings file.
///
/// The measurement is `take_clipboard_request` — the only way an OSC 52 write ever
/// leaves this crate — with a request the parser really produced, under each policy.
/// A round trip through `Settings` would prove nothing: the failure mode this row
/// exists to avoid is a setting that persists and changes nothing.
///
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
    let mut set = |renderer: &mut Renderer, chip: &str| {
        renderer
            .settings
            .borrow_mut()
            .set(mt_core::Field::Bell, &mt_core::Value::Text(String::from(chip)));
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
    renderer
        .settings
        .borrow_mut()
        .set(mt_core::Field::Bell, &mt_core::Value::Text(String::from("visual")));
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
    assert!(half < 0.55 / 2.0, "a linear ramp would sit at or above half");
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
    assert!((clear[3] - 0.7).abs() < 1e-12, "the alpha did not reach the clear");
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

    set(&mut renderer, 1.0);
    assert_eq!(
        renderer.clear_color_rgba(),
        untouched,
        "back at 100 % the clear is not what it was"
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
        renderer
            .settings
            .borrow_mut()
            .set(mt_core::Field::WindowCloseOnExit, &mt_core::Value::Bool(wanted));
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

/// `Apply::Regrid` is measured here rather than asserted in `mt-core`: both rows
/// re-lay the grid and hand the child a new window, and no `Live` row does.
///
/// This is `R9e-01`'s witness. The row was filed because `Field::apply()` had no
/// caller anywhere in the workspace, so the enum could say anything; reading the call
/// sites moved `UiZoom` from `Live` to `Regrid`, and this is what makes that reading
/// checkable. `session_grid` is the half that proves the child was told — it moves
/// only through `resize_session`, on the same call whose `notify_child` reaches
/// `Pty::resize` and `TIOCSWINSZ`.
#[test]
fn both_regrid_rows_move_the_grid_and_no_live_row_does() {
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

    // A second `Live` control, and it is the whole reason `FontFamily` is not `Regrid`
    // (`R9b-05`): it takes the same `regrid_font` path `FontSize` does, but the cell is
    // `size × CELL_WIDTH_RATIO` by `round(size × LINE_HEIGHT_RATIO)`, both functions of
    // the size alone — so no family moves a column or a row, and a row tagged "resizes
    // the grid" would be claiming something the user can check.
    //
    // **After the loop, not before it.** The layout above is recomputed for the first
    // time since `session` was attached, so the first regrid also absorbs the dock band
    // `chrome_wanted` only now asks for: measured here as 11 rows → 9, which is the
    // session's chrome and not the font's.
    let before = grid(&renderer);
    renderer.apply_setting(
        mt_core::Field::FontFamily,
        &mt_core::Value::Text(String::from("Helvetica")),
    );
    if renderer.atlas().font().family() == "Helvetica" {
        assert_eq!(
            grid(&renderer),
            before,
            "a family change moved the grid, so `FontFamily` is a Regrid after all"
        );
        assert_eq!(
            mt_core::Field::FontFamily.apply(),
            mt_core::settings::Apply::Live
        );
    } else {
        eprintln!("Helvetica unavailable; the family control did not run");
    }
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

    renderer.set_live_resizing(true);
    for step in 0..10 {
        renderer.resize(1200.0 - f64::from(step) * 60.0, 700.0, 2.0);
    }
    renderer.set_live_resizing(false);
    // Mouse-up. AppKit sends the size the drag already ended on.
    renderer.resize(1200.0 - 9.0 * 60.0, 700.0, 2.0);

    let moved = renderer.rows.iter().any(|row| row.prev_y != row.y);
    assert!(
        !moved,
        "the release still had distance to animate — the drag no longer keeps up"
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
    assert_eq!(renderer.session.as_ref().unwrap().view_offset(), model_offset);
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
        assert!(renderer.scroll.is_at_bottom(), "primary scroll leaked into alt");
        assert_eq!(renderer.layout.chrome_bottom, 0.0, "alt kept primary bottom chrome");

        renderer
            .session
            .as_mut()
            .unwrap()
            .feed_bytes(b"\x1b[?1049l");
        renderer.poll_session(1.05 + f64::from(cycle) * 0.1);
        assert!(!renderer.alt_screen());
        assert!(
            (renderer.scroll.position().fract() - fractional).abs() < 1e-9,
            "alternate-screen cycle {cycle} accumulated fractional drift"
        );
        let expected = renderer.scroll.placement(renderer.layout.cell_h).lines
            + renderer.anchor_gap().1;
        assert_eq!(
            renderer.session.as_ref().unwrap().view_offset(),
            expected,
            "alternate-screen cycle {cycle} left model and animator desynchronised"
        );
    }
}

/// The wiring, not the helper: `resize` is not the only path that reflows.
///
/// Mouse-up does not always arrive with another resize event, so ending the live
/// resize must perform its unbounded pass immediately. A font-size step reflows from
/// another place. Both move `view_offset` exactly as a window resize does, so both
/// have to hand it to the animator.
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

    // Deep enough that the anchor sits outside the drag's bounded window, which is
    // what leaves the unbounded pass something left to move.
    let back = renderer.scrollback_lines() - 8.0;
    assert!(back > 0.0, "the setup produced no history to scroll into");
    renderer.scroll_drag(back, 0.0);

    // A drag, then mouse-up at the size the drag ended on — no resize event or frame
    // rebuild follows, so the release itself must finish the reflow.
    renderer.set_live_resizing(true);
    renderer.resize(600.0, 700.0, 2.0);
    let before = renderer.session.as_ref().expect("no session").view_offset();
    renderer.set_live_resizing(false);
    let after = renderer.session.as_ref().expect("no session").view_offset();
    assert_ne!(
        after, before,
        "the unbounded pass moved nothing, so this proves nothing"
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
    assert!(should_resize_pty(true, false, true), "local grid is out of date");
    assert!(
        !should_resize_pty(true, true, false),
        "pending child notification must not repeat a same-grid live reflow"
    );
    assert!(should_resize_pty(false, true, false), "mouse-up unbounded pass");
    assert!(should_resize_pty(false, true, true));

    // The one case that sends nothing: `setFrameSize:` arrives far more often than
    // the column count moves, and each of these is an ioctl and a prompt redraw.
    assert!(!should_resize_pty(false, false, false), "nothing changed shape");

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

/// Stepping onto a hit that is already on screen must not move the view: the key
/// changes which match is washed strongly, and nothing else.
#[test]
fn a_visible_match_does_not_move_the_view() {
    // Live row 0 on line 900, the view scrolled back to 800, twenty-four rows.
    assert_eq!(reveal_offset(800, 800, 900, 24), None);
    assert_eq!(reveal_offset(823, 800, 900, 24), None);
    assert!(reveal_offset(824, 800, 900, 24).is_some(), "the row below the view");
    // A zero-row viewport has nowhere to reveal anything.
    assert_eq!(reveal_offset(10, 800, 900, 0), None);
}

/// A match becomes one run per display row it covers, and only for the rows on
/// screen. A run handed over whole would draw straight off the end of the row it
/// started on — `recolour_matches` clamps, but the wash is geometry and would not.
#[test]
fn a_match_becomes_one_run_per_row_it_covers() {
    use crate::search::Match;
    let mut runs = Vec::new();

    // Wholly inside one row.
    push_match_runs(Match { line: 105, col: 3, len: 4 }, 100, 24, 80, &mut runs);
    assert_eq!(runs, vec![(5, 3, 4)]);

    // Across a wrap: the tail of one row and the head of the next.
    runs.clear();
    push_match_runs(Match { line: 105, col: 78, len: 5 }, 100, 24, 80, &mut runs);
    assert_eq!(runs, vec![(5, 78, 2), (6, 0, 3)]);

    // Half off the top edge: the visible half survives, as the selection band does.
    runs.clear();
    push_match_runs(Match { line: 99, col: 78, len: 5 }, 100, 24, 80, &mut runs);
    assert_eq!(runs, vec![(0, 0, 3)]);

    // And a match nowhere near the view draws nothing at all.
    runs.clear();
    push_match_runs(Match { line: 40, col: 0, len: 6 }, 100, 24, 80, &mut runs);
    assert!(runs.is_empty());

    // A run that reaches the bottom edge keeps only the rows that exist.
    runs.clear();
    push_match_runs(Match { line: 123, col: 76, len: 8 }, 100, 24, 80, &mut runs);
    assert_eq!(runs, vec![(23, 76, 4)]);
}

/// A match above the view comes back as a model offset measured from live row 0, with
/// the hit a third of the way down rather than jammed against the top edge.
#[test]
fn revealing_a_match_lands_it_below_the_top_edge() {
    // rows/3 = 8, so line 500 wants line 492 on the top row: 900 - 492.
    assert_eq!(reveal_offset(500, 800, 900, 24), Some(408));
    // And a match below the view scrolls back down towards the live screen.
    assert_eq!(reveal_offset(890, 800, 900, 24), Some(18));
    // The oldest lines in the buffer cannot ask for a top above the buffer itself.
    assert_eq!(reveal_offset(2, 800, 900, 24), Some(900));
}

/// §3.6: the recoloured glyph is the primary signal, so it is a per-cell `fg`
/// change — and it must touch the matched cells and nothing else.
#[test]
fn recolouring_touches_exactly_the_matched_cells() {
    let mut cells = vec![CellInstance::blank(); 8];
    for cell in &mut cells {
        cell.fg = 0x1111_11ff;
    }
    recolour_matches(&mut cells, 4, &[(1, 1, 2)], 0xaabb_ccff);

    // Row 1 starts at index 4; the run covers 5 and 6.
    assert_eq!(cells[4].fg, 0x1111_11ff, "before the run");
    assert_eq!(cells[5].fg, 0xaabb_ccff);
    assert_eq!(cells[6].fg, 0xaabb_ccff);
    assert_eq!(cells[7].fg, 0x1111_11ff, "after the run");
    assert_eq!(cells[0].fg, 0x1111_11ff, "another row entirely");
}

/// A run reported at the very end of a row must not bleed into the next one.
#[test]
fn recolouring_stops_at_the_row_edge() {
    let mut cells = vec![CellInstance::blank(); 8];
    recolour_matches(&mut cells, 4, &[(0, 3, 3)], 0xaabb_ccff);
    assert_eq!(cells[3].fg, 0xaabb_ccff);
    assert_eq!(cells[4].fg, 0, "the run was clamped to its own row");
}

#[test]
fn srgb_transfer_matches_known_points() {
    assert!((srgb_to_linear(0) - 0.0).abs() < 1e-9);
    assert!((srgb_to_linear(255) - 1.0).abs() < 1e-9);
    // 8/255 = 0.031373, on the linear segment: /12.92
    assert!((srgb_to_linear(8) - 0.031_372_549 / 12.92).abs() < 1e-9);
    // 128/255 is on the power segment; the midpoint must not be 0.5.
    let mid = srgb_to_linear(128);
    assert!(mid > 0.21 && mid < 0.22, "got {mid}");
}

#[test]
fn transfer_is_monotonic() {
    let mut prev = -1.0;
    for b in 0..=255u8 {
        let v = srgb_to_linear(b);
        assert!(v > prev, "not monotonic at {b}");
        prev = v;
    }
}

#[test]
fn staggered_animation_duration_reaches_the_rightmost_column() {
    let animations = BatchAnimations {
        max_morph_col: Some(119),
        ..Default::default()
    };
    // With the New line row `off`, the scramble's own stagger is the only clock, so
    // this stays the figure the pass was written against.
    let motion = MotionVariants {
        new_line: variants::NewLine::Off,
        keypress: variants::Keypress::Off,
        ..MotionVariants::default()
    };
    let duration = animation_duration(animations, fx::ALL, true, motion);
    assert!((duration - 1.102).abs() < 1e-9, "got {duration}");
}

/// §0.5: the dock's pacer window follows the selected Keypress chip. Grid rewrite
/// flags must never borrow this clock now that typed input lives outside the grid.
#[test]
fn the_pacer_window_follows_the_chosen_variant() {
    let with = |keypress, scale| {
        keypress_animation_duration(
            true,
            MotionVariants {
                keypress,
                scale,
                ..MotionVariants::default()
            },
        )
    };
    // `Heat` runs 460 ms against `Fade`'s 110 — the window has to cover it.
    assert!((with(variants::Keypress::Heat, 1.0) - 0.460).abs() < 1e-9);
    assert!((with(variants::Keypress::Fade, 1.0) - 0.110).abs() < 1e-9);
    // §0.1: `s` scales every number.
    assert!((with(variants::Keypress::Heat, 2.0) - 0.920).abs() < 1e-9);
    // §9: Duration 0 is every row off, so there is nothing to stay awake for.
    assert_eq!(with(variants::Keypress::Heat, 0.0), 0.0);
    assert_eq!(with(variants::Keypress::Off, 1.0), 0.0);

    let rewrite = BatchAnimations {
        short_morph: true,
        ..Default::default()
    };
    assert_eq!(
        animation_duration(rewrite, 0, true, MotionVariants::default()),
        0.0,
        "a grid rewrite borrowed the dock's Keypress clock"
    );
}

/// The caret belongs to a cell. Scrolled back, it must travel down with its line
/// rather than stay put and blink over whatever history happens to be there.
#[test]
fn the_caret_follows_its_line_down_as_the_view_scrolls_back() {
    // Prompt on the last row of a 24-row screen, view at the bottom.
    assert_eq!(cursor_view_row(23.0, 0, 24), Some(23.0));

    // Scrolled back one line: the prompt is now off the bottom edge.
    assert_eq!(cursor_view_row(23.0, 1, 24), None);

    // A caret higher up stays visible, one row further down for each line back.
    assert_eq!(cursor_view_row(10.0, 0, 24), Some(10.0));
    assert_eq!(cursor_view_row(10.0, 5, 24), Some(15.0));
    assert_eq!(cursor_view_row(10.0, 13, 24), Some(23.0));
    assert_eq!(
        cursor_view_row(10.0, 14, 24),
        None,
        "scrolled past the bottom"
    );
}

/// The caret's row is animated, so it arrives fractional. The offset must ride on
/// top of that rather than replace it.
#[test]
fn a_mid_animation_caret_keeps_its_fraction_through_the_offset() {
    assert_eq!(cursor_view_row(4.25, 3, 24), Some(7.25));
}

#[test]
fn a_caret_deep_in_history_is_not_drawn_at_all() {
    assert_eq!(cursor_view_row(12.0, 5_000, 24), None);
}

#[test]
fn reduce_motion_keeps_flash_but_drops_morph() {
    let animations = BatchAnimations {
        max_morph_col: Some(119),
        short_morph: true,
        flash: true,
    };
    let motion = MotionVariants::default();
    assert_eq!(
        animation_duration(animations, fx::ALL, false, motion),
        FLASH_DURATION
    );
    assert_eq!(
        animation_duration(animations, fx::MORPH, false, motion),
        0.0
    );
}

/// DECSCUSR's blink bit reaching the caret the same way its shape already does —
/// a program that asks for a solid block (`CSI 2 SP q`) must not keep blinking
/// under the user's own Typography setting. Set the renderer's own setting to the
/// *opposite* of what the program asks, both directions, so a version of this test
/// that only read the raw model field (and never touched `resolved_cursor_blink`'s
/// override) could not pass by accident.
#[test]
fn cursor_blink_state_is_read_by_the_renderer() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let Ok(mut session) = Session::spawn(WinSize {
        cols: 80,
        rows: 24,
        width_px: 640,
        height_px: 384,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    // Fed straight into the model rather than written to the pty and waited on: a
    // real shell's echo of raw bytes is exactly what `session.rs`'s own pty tests
    // exercise, and routing through it here would make this test's timing depend
    // on the child's line discipline instead of on the one thing it actually
    // checks — whether the renderer reads what the model already has.
    renderer.cursor_blink = true; // user setting says "blink"
    session.term_mut().advance(b"\x1b[2 q", 0); // program says "solid"
    renderer.session = Some(session);
    assert_eq!(
        renderer.cursor_blink_for_test(),
        Some(false),
        "DECSCUSR's blink bit never reached the model"
    );
    assert!(
        !renderer.resolved_cursor_blink(),
        "the program's DECSCUSR must override the user's own blink setting"
    );

    // And the reverse: a program asking for blink must win over a user setting of
    // solid, not just happen to agree with a `true` default.
    renderer.cursor_blink = false;
    renderer.session.as_mut().unwrap().term_mut().advance(b"\x1b[1 q", 0);
    assert!(
        renderer.resolved_cursor_blink(),
        "the program's DECSCUSR must override the user's own solid setting"
    );
}

/// A link is in the design "only as the ⌘-hover link
/// underline". End to end through the wiring the unit tests cannot see — `FlagRows`,
/// which decides whether the decoration pass runs at all, and the rebuild, which
/// writes fresh flags over the mark.
#[test]
fn a_link_is_underlined_only_while_the_pointer_is_on_it() {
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
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    const URL: &str = "https://example.dev/x";
    session.term_mut().advance(b"see https://example.dev/x here", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let underlined = |r: &Renderer| -> Vec<u16> {
        (0..r.layout.cols)
            .filter(|&col| {
                r.cells[usize::from(col)].flags & crate::grid::flags::UNDERLINE != 0
            })
            .collect()
    };
    let span: Vec<u16> = (4..4 + URL.len() as u16).collect();

    assert!(
        underlined(&renderer).is_empty(),
        "a link nobody is pointing at was underlined"
    );
    assert_eq!(
        renderer.flag_rows.span(),
        None,
        "the decoration pass runs for a screen with nothing decorated on it"
    );

    assert!(
        renderer.set_link_hover(Some((6, 0)), 0.0),
        "the pointer is on the URL, so the cursor has to be told"
    );
    assert_eq!(underlined(&renderer), span, "the hover marked the wrong cells");
    assert_eq!(
        renderer.flag_rows.span(),
        Some((0, 0)),
        "the marked row never reaches the decoration pass"
    );

    // Output arriving under a held ⌘ rebuilds the row and writes fresh flags over the
    // mark; the post-pass has to put it back.
    renderer.rebuild_grid();
    assert_eq!(
        underlined(&renderer),
        span,
        "the rebuild took the hover underline away"
    );

    assert!(
        !renderer.set_link_hover(None, 0.0),
        "nothing is under the pointer once ⌘ is released"
    );
    assert!(
        underlined(&renderer).is_empty(),
        "the underline outlived the hover"
    );
    assert_eq!(renderer.flag_rows.span(), None);

    // And the click still resolves, now that it scans the row itself.
    assert_eq!(renderer.link_target((6, 0)).as_deref(), Some(URL));
    assert_eq!(
        renderer.link_target((1, 0)),
        None,
        "`see` is not a link, whatever the row also holds"
    );
}

/// B4, end to end: an OSC 8 hyperlink is clickable and hoverable.
///
/// The visible text is deliberately **not** a URL. That is the whole difference from
/// the scanner above and the reason B4 could not be served by it: `click here` is
/// prose, and only the program's own `OSC 8` says where it goes. A terminal that
/// scans text alone cannot open this link at all, whatever the scan is worth.
#[test]
fn an_osc_8_hyperlink_is_clickable_though_its_text_is_not_a_url() {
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
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    const URL: &str = "https://example.dev/ticket/42";
    session
        .term_mut()
        .advance(b"see \x1b]8;;https://example.dev/ticket/42\x07click here\x1b]8;;\x07 ok", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    // "see " is columns 0..4, "click here" is 4..14, " ok" follows.
    assert_eq!(
        renderer.link_target((6, 0)).as_deref(),
        Some(URL),
        "a click inside the link did not reach the program's own target"
    );
    assert_eq!(
        renderer.link_target((1, 0)),
        None,
        "`see` is outside the link and must not open it"
    );
    assert_eq!(
        renderer.link_target((15, 0)),
        None,
        "the empty OSC 8 closed the link and the text after it is plain"
    );

    // And the hover underlines exactly the linked run — no scan, the model knew.
    let underlined = |r: &Renderer| -> Vec<u16> {
        (0..r.layout.cols)
            .filter(|&col| {
                r.cells[usize::from(col)].flags & crate::grid::flags::UNDERLINE != 0
            })
            .collect()
    };
    assert!(renderer.set_link_hover(Some((6, 0)), 0.0));
    assert_eq!(
        underlined(&renderer),
        (4..14).collect::<Vec<u16>>(),
        "the hover underlined something other than the link's own cells"
    );
    assert!(!renderer.set_link_hover(Some((1, 0)), 0.0));
    assert!(underlined(&renderer).is_empty());
}

/// SGR 8, end to end: the parser's `ext` bit, through the instance builder, to a cell
/// that draws nothing. The character stays in the model on purpose — that is what lets
/// a ⌘C of what was typed at a password prompt still copy it.
#[test]
fn a_concealed_run_draws_no_glyph_but_keeps_its_text() {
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
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    // `pw:` visible, `secret` concealed, `!` visible again once SGR 28 closes it.
    session.term_mut().advance(b"pw:\x1b[8msecret\x1b[28m!", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let glyph = |col: usize| renderer.cells[col].glyph;
    assert_ne!(glyph(0), mt_atlas::BLANK_INDEX, "`p` is not concealed");
    for col in 3..9 {
        assert_eq!(
            glyph(col),
            mt_atlas::BLANK_INDEX,
            "column {col} of the concealed run drew its glyph"
        );
    }
    assert_ne!(glyph(9), mt_atlas::BLANK_INDEX, "SGR 28 reopened the run");

    let session = renderer.session.as_ref().expect("no session");
    let text: String =
        (3..9).filter_map(|col| session.cell(col, 0).map(|c| c.ch)).collect();
    assert_eq!(text, "secret", "the model dropped what was concealed");
}

/// Closing has to survive being asked twice. Both close paths funnel through
/// `teardown_window_runtime`, and a pane closed with `⌘W` inside a window the user
/// then closes would reach it a second time — on a `Session` that is already gone.
#[test]
fn closing_a_session_is_idempotent() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.session.is_none() {
        eprintln!("no shell; skipping");
        return;
    }
    assert!(
        renderer.git_watcher.is_some(),
        "the git watcher is the session's, so it starts with one"
    );

    renderer.close_session();
    assert!(renderer.session.is_none(), "the session was not taken");
    assert!(
        renderer.git_watcher.is_none(),
        "the watcher thread outlived the shell whose cwd it was polling"
    );

    // The one that matters: no second `Session` to shut down, no second detached
    // escalation thread, no panic.
    renderer.close_session();
    assert!(renderer.session.is_none());
}

/// SGR 5, end to end: the parser's `ext` bit, through the instance builder and the
/// row counter, to a uniform that turns the ink off and a pacer that wakes the window
/// to show it — and to nothing at all on a terminal with no blinking cell.
#[test]
fn a_blinking_run_draws_on_a_clock_and_costs_nothing_without_one() {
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
    let Ok(mut session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(b"ok:\x1b[5malert\x1b[25m.", 0);
    renderer.session = Some(session);
    renderer.rebuild_grid();

    let blinking = |r: &Renderer, col: usize| r.cells[col].flags & crate::grid::flags::BLINK != 0;
    assert!(!blinking(&renderer, 0), "`o` is not blinking");
    for col in 3..8 {
        assert!(blinking(&renderer, col), "column {col} of the run is not marked");
    }
    assert!(!blinking(&renderer, 8), "SGR 25 left the rest of the row blinking");
    assert!(renderer.flag_rows.any_blink(), "no row was counted as blinking");

    // The waveform, through the uniform the shader multiplies by. Both phases are
    // reachable inside one period, so this cannot pass by the value never moving.
    let alpha_at = |renderer: &mut Renderer, t: f64| {
        renderer.clock.tick(t);
        renderer.uniforms().blink_alpha
    };
    let period = std::f64::consts::TAU * 0.290;
    let phases: Vec<f32> = (0..24)
        .map(|step| alpha_at(&mut renderer, f64::from(step) * period / 24.0))
        .collect();
    assert!(phases.contains(&1.0), "the ink never came on");
    assert!(phases.contains(&0.0), "the ink never went off");

    // Reduce Motion holds it solid: a blink is the effect that preference is for.
    renderer.motion_enabled = false;
    let solid: Vec<f32> = (0..24)
        .map(|step| alpha_at(&mut renderer, f64::from(step) * period / 24.0))
        .collect();
    assert!(
        solid.iter().all(|a| *a == 1.0),
        "Reduce Motion left the text blinking: {solid:?}"
    );

    // And a terminal with nothing blinking counts nothing, so it schedules nothing.
    renderer
        .session
        .as_mut()
        .expect("no session")
        .term_mut()
        .advance(b"\x1b[2J\x1b[H", 0);
    renderer.rebuild_grid();
    assert!(
        !renderer.flag_rows.any_blink(),
        "the count outlived the run that was cleared away"
    );
}

/// A split opens where the pane it came from was.
///
/// Asserted against the child's own `getcwd` — `/bin/pwd`, not the inherited `$PWD` —
/// because a `start_session_in` that quietly dropped the directory would leave a
/// perfectly good session behind too.
#[test]
fn a_session_started_in_a_directory_opens_there() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    let dir = std::env::temp_dir().join(format!("mt-gpu-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("could not make a directory to open in");
    // `/var` is a symlink to `/private/var`, and `getcwd` answers with the resolved
    // path — so the needle has to be resolved too.
    let want = std::fs::canonicalize(&dir)
        .expect("could not resolve the directory")
        .to_string_lossy()
        .into_owned();

    renderer.start_session_in(Some(dir.as_path()));
    let Some(session) = renderer.session.as_mut() else {
        eprintln!("no shell; skipping");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    session.write(b"/bin/pwd\r");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    // The rows joined without separators: a path this long wraps at any ordinary
    // window width, and the join is what puts it back together.
    let screen = |session: &mt_core::Session| {
        (0..session.rows())
            .flat_map(|row| {
                (0..session.cols()).map(move |col| (col, row))
            })
            .map(|(col, row)| session.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect::<String>()
    };
    let mut found = false;
    while std::time::Instant::now() < deadline && !found {
        session.pump(0);
        found = screen(session).contains(&want);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let shown = screen(session);
    renderer.close_session();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        found,
        "the shell started somewhere other than {want}; the screen read:\n{shown}"
    );
}

/// The other half of the same signature: no directory falls back to `$HOME`, and a
/// session that never reported one over OSC 7 has nothing to hand the next split.
#[test]
fn a_session_started_without_a_directory_still_starts() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    assert_eq!(renderer.session_cwd(), None, "no session, no directory");
    renderer.start_session_in(None);
    if renderer.session.is_none() {
        eprintln!("no shell; skipping");
        return;
    }
    // OSC 7 arrives with the first prompt, so the only thing that can be asserted
    // synchronously is that asking costs nothing and answers honestly.
    assert_eq!(
        renderer.session_cwd(),
        None,
        "a shell that has not reported yet claimed a directory"
    );
    renderer.close_session();
}

/// A fresh window has no pane to inherit from — `start_session_in(None)` — and should
/// still land where every other terminal's new-window default does: `$HOME`, not the
/// app process's own directory.
#[test]
fn a_session_started_without_a_directory_opens_at_home() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    let Some(home) = std::env::var_os("HOME") else {
        eprintln!("no HOME; skipping");
        return;
    };
    let want = std::fs::canonicalize(&home)
        .expect("could not resolve HOME")
        .to_string_lossy()
        .into_owned();

    renderer.start_session_in(None);
    let Some(session) = renderer.session.as_mut() else {
        eprintln!("no shell; skipping");
        return;
    };
    session.write(b"/bin/pwd\r");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let screen = |session: &mt_core::Session| {
        (0..session.rows())
            .flat_map(|row| (0..session.cols()).map(move |col| (col, row)))
            .map(|(col, row)| session.cell(col, row).map_or(' ', |cell| cell.ch))
            .collect::<String>()
    };
    let mut found = false;
    while std::time::Instant::now() < deadline && !found {
        session.pump(0);
        found = screen(session).contains(&want);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let shown = screen(session);
    renderer.close_session();
    assert!(
        found,
        "the shell started somewhere other than $HOME ({want}); the screen read:\n{shown}"
    );
}
