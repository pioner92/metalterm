#![cfg(test)]

use super::*;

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
        let report = format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes();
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
        let report =
            |text: &str| format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes();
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
        f64::from(ghost.origin[1]) + f64::from(renderer.decay.feed_shift(renderer.feed_origin()))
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
        let report =
            |text: &str| format!("\x1b]7784;buf;{};{text}\x07", text.chars().count()).into_bytes();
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
    assert_eq!(
        one,
        vec![('i', 6.0)],
        "one Backspace scatters one character"
    );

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

/// The dock replaces the shell's prompt, so a prompt at the live screen's content edge
/// is not feed content. Counting it kept one transparent terminal row between the last
/// output row and the dock; a multi-line theme kept every prompt row as empty space.
#[test]
fn a_trailing_live_prompt_does_not_count_toward_the_feed_height() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 40,
        rows: 8,
        width_px: 320,
        height_px: 128,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(
        b"output\r\n\x1b]133;A\x07user@host ~/src\r\n> \x1b]133;B\x07\x1b]7784;buf;0;\x07",
        100,
    );

    assert_eq!(
        feed_used_rows(&session),
        3,
        "the model still owns all three rows"
    );
    assert_eq!(trailing_live_prompt_rows(&session), 2);
    assert_eq!(
        feed_anchor_rows(&session),
        Some(1),
        "only the output row belongs to the visible feed"
    );
}

/// `anchor_gap` may hold history in the model's viewport while the visual scroll
/// animator remains at its bottom stop. Prompt suffix detection must therefore use live
/// screen coordinates, not the currently visible viewport, or the fill turns the prompt
/// off-screen and makes the next calculation put it back in an endless one-row toggle.
#[test]
fn trailing_prompt_detection_is_independent_of_the_view_offset() {
    let Ok(mut session) = mt_core::Session::spawn(WinSize {
        cols: 40,
        rows: 4,
        width_px: 320,
        height_px: 64,
    }) else {
        eprintln!("no shell; skipping");
        return;
    };
    session.term_mut().advance(
        b"one\r\ntwo\r\nthree\r\nfour\r\noutput\r\n\x1b]133;A\x07> \x1b]133;B\x07\x1b]7784;buf;0;\x07",
        100,
    );
    let before = feed_anchor_rows(&session);
    assert_eq!(trailing_live_prompt_rows(&session), 1);
    assert!(
        session.scrollback_len() > 0,
        "the setup produced no history"
    );

    session.scroll_view(1);

    assert_eq!(trailing_live_prompt_rows(&session), 1);
    assert_eq!(feed_anchor_rows(&session), before);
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
    session.term_mut().advance(
        b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]7784;buf;2;ls\x07ls",
        100,
    );
    let anchor_before = feed_anchor_rows(&session);
    assert_eq!(anchor_before, Some(0));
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
    assert_eq!(
        trailing_live_prompt_rows(&session),
        0,
        "a prompt with completion rows below it is not a removable suffix"
    );
    assert_ne!(feed_anchor_rows(&session), anchor_before);

    // Once ZLE removes the menu, the cached height contracts as well; otherwise
    // fixing the overlap would leave an empty two-row gap above the dock.
    session.term_mut().advance(b"\x1b[2J\x1b[H$ ls", 120);
    assert_eq!(session.content_rows(), 1);
    assert_eq!(feed_used_rows(&session), 1);
    assert_eq!(feed_anchor_rows(&session), anchor_before);
}

#[test]
fn sparse_feed_obeys_the_spawned_sessions_anchor_policy() {
    assert!(feed_anchor_enabled(mt_core::ScreenMode::Primary, true));
    assert!(!feed_anchor_enabled(mt_core::ScreenMode::Primary, false));
    assert!(!feed_anchor_enabled(mt_core::ScreenMode::Alternate, true));
}

/// OMP is a raw-input TUI on the primary screen, so it reclaims the dock without taking
/// the alternate screen. Its streaming renderer repeatedly clears and rebuilds a
/// different-height transcript, then scrolls it once the window fills. The shell's sparse
/// bottom anchor and Metalterm's feed motion must both leave with the dock, or the two
/// phases translate the complete surface for different reasons.
#[test]
fn a_primary_screen_agent_owns_its_anchor_and_repaint_motion() {
    // Exhaust the matrix rather than sampling it: the two new cells are precisely
    // primary + Submitted/Active, and every other combination is a negative control.
    for mode in [mt_core::ScreenMode::Primary, mt_core::ScreenMode::Alternate] {
        for bottom_anchor in [false, true] {
            for handoff in [
                InlineAgentDock::Held,
                InlineAgentDock::Submitted,
                InlineAgentDock::Active,
            ] {
                let primary_shell =
                    mode == mt_core::ScreenMode::Primary && handoff == InlineAgentDock::Held;
                assert_eq!(
                    feed_anchor_enabled_for_dock(mode, bottom_anchor, handoff),
                    primary_shell && bottom_anchor,
                    "anchor: {mode:?}, bottom={bottom_anchor}, {handoff:?}"
                );
                assert_eq!(
                    feed_motion_enabled(mode, handoff),
                    primary_shell,
                    "motion: {mode:?}, {handoff:?}"
                );
            }
        }
    }
}

/// Observation changes `Held → Active` after the parser pump has already classified
/// arrived rows. The frame boundary is the last authority before uniforms are uploaded:
/// it must settle both kinds of renderer-owned motion there, then leave the ordinary
/// shell path able to animate again after the agent exits.
#[test]
fn a_primary_agent_atomically_settles_inflight_renderer_motion() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    let Ok(session) = mt_core::Session::spawn(renderer.win_size()) else {
        eprintln!("no shell; skipping");
        return;
    };
    renderer.session = Some(session);
    renderer.refresh_row_infos();
    // Exercise the dangerous cheap path: these rows are already upload-ready, so
    // cancelling a translate has to move them now. A dirty grid would be rebuilt from
    // the settled state later in this same frame and could not expose a stale offset.
    renderer.grid_dirty = false;
    renderer.inline_agent_dock = InlineAgentDock::Active;
    renderer.new_rows = (0, 1);
    renderer.rewrapped = true;
    renderer.scroll.note_feed(1.0, 1.0, false);
    renderer.apply_scroll(1.0);
    assert!(renderer.scroll.feed_is_animating());
    assert!(
        (renderer.feed_origin() - renderer.content_origin()).abs() > 1.0,
        "the setup did not put a renderer-owned shift on screen"
    );

    renderer.note_feed_displacement(1.0);

    assert_eq!(renderer.new_rows, (u32::MAX, 0));
    assert!(!renderer.scroll.feed_is_animating());
    assert!(!renderer.rewrapped);
    assert!(
        (renderer.feed_origin() - renderer.content_origin()).abs() < f64::EPSILON,
        "cancelling the lift left rows at a stale animated position"
    );

    // Returning to Held restores the old path; suppression is a state, not a latch.
    renderer.inline_agent_dock = InlineAgentDock::Held;
    renderer.new_rows = (5, 2);
    renderer.scroll.note_feed(1.0, 1.0, false);
    renderer.apply_scroll(2.0);
    renderer.last_content_origin = Some(renderer.content_origin());
    renderer.note_feed_displacement(2.0);
    assert_eq!(renderer.new_rows, (5, 2));
    assert!(renderer.scroll.feed_is_animating());

    // The structural path settles at the same point. Here `apply_scroll` deliberately
    // cannot patch the old RowInfo buffer because the whole grid is due for rebuild;
    // `prepare_frame_unpaced` must rebuild it from the already-cancelled state before
    // anything is uploaded.
    renderer.inline_agent_dock = InlineAgentDock::Active;
    renderer.new_rows = (6, 3);
    renderer.rewrapped = true;
    renderer.grid_dirty = true;
    assert!(renderer.prepare_frame_unpaced(3.0, 0.016).is_some());
    assert_eq!(renderer.new_rows, (u32::MAX, 0));
    assert!(!renderer.scroll.feed_is_animating());
    assert!(
        (renderer.feed_origin() - renderer.content_origin()).abs() < f64::EPSILON,
        "the dirty-grid rebuild uploaded an animated offset"
    );
    // `flush_pty_resize` may rewrap during the rebuild, after this frame's motion
    // measurement. It is only a marker for the next measurement; the raw-primary path
    // consumes it without arming a lift.
    renderer.note_feed_displacement(3.016);
    assert!(!renderer.rewrapped);
    assert!(!renderer.scroll.feed_is_animating());
}

/// The new suppression is not a generic "motion off" state. Alternate screens retain
/// their original lifecycle, and a renderer without a session still takes the original
/// first-frame path. These negative controls protect both boundaries explicitly.
#[test]
fn non_agent_surfaces_keep_their_existing_feed_motion_lifecycle() {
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
    session.term_mut().advance(b"\x1b[?1049h", 0);
    renderer.session = Some(session);
    renderer.inline_agent_dock = InlineAgentDock::Active;
    renderer.new_rows = (7, 4);
    renderer.rewrapped = true;
    renderer.scroll.note_feed(1.0, 1.0, false);
    renderer.last_content_origin = Some(renderer.content_origin());

    renderer.note_feed_displacement(4.0);

    assert_eq!(renderer.new_rows, (7, 4));
    assert!(!renderer.scroll.feed_is_animating());
    assert!(!renderer.rewrapped);

    // Dropping the session makes `screen_mode` None. That path originally returned on
    // its first observation without cancelling anything, and still must.
    renderer.session.take();
    renderer.new_rows = (8, 5);
    renderer.scroll.note_feed(1.0, 1.0, false);
    renderer.last_content_origin = None;
    renderer.note_feed_displacement(5.0);
    assert_eq!(renderer.new_rows, (8, 5));
    assert!(renderer.scroll.feed_is_animating());
}

#[test]
fn new_line_slide_enters_toward_the_layouts_content_flow() {
    assert_eq!(new_line_slide_direction(true), 1.0);
    assert_eq!(new_line_slide_direction(false), -1.0);
}

#[test]
fn dockless_commits_use_the_first_c_event_and_enter_from_the_top_grid() {
    // There is no previous dock-owned Input block on the first command. The C event is
    // nevertheless authoritative for a plain grid, which fixes the missing first flight.
    assert_eq!(
        commit_handoff(false, None, true, &[7]),
        Some((7, CommitSource::TopGrid))
    );
    // Later commands take the newest event rather than a stale semantic snapshot.
    assert_eq!(
        commit_handoff(false, Some(7), true, &[7, 8]),
        Some((8, CommitSource::TopGrid))
    );
}

#[test]
fn a_top_grid_commit_starts_one_row_above_and_moves_down() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    renderer.rows = vec![crate::grid::RowInfo {
        y: 200.0,
        prev_y: 200.0,
        block: 7,
        packed: u32::from(mt_core::row_flags::PROMPT),
        ..Default::default()
    }];

    renderer.begin_commit(0.0, 7, CommitSource::TopGrid);

    assert!(
        renderer.commit_active,
        "the first grid commit did not animate"
    );
    assert_eq!(renderer.commit_block, 7);
    assert_eq!(renderer.commit_from[0], 0.0);
    assert_eq!(
        renderer.commit_from[1],
        -(renderer.layout.cell_h as f32),
        "device-space y must start above the settled row so it travels downward"
    );
}

#[test]
fn a_default_dock_commit_keeps_the_legacy_measured_origin() {
    let Ok(ctx) = crate::context::GpuContext::new(crate::gpu::DRAWABLE_FORMAT) else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let Ok(mut renderer) = Renderer::new(std::rc::Rc::clone(&ctx), 2.0) else {
        eprintln!("no renderer; skipping");
        return;
    };
    let settled_y = 200.0;
    renderer.rows = vec![crate::grid::RowInfo {
        y: settled_y,
        prev_y: settled_y,
        block: 7,
        packed: u32::from(mt_core::row_flags::PROMPT),
        ..Default::default()
    }];
    let (band_top, band_height) = renderer.layout.card_band();
    let band = crate::elements::kit::Rect {
        x: 0.0,
        y: band_top,
        w: renderer.layout.viewport[0],
        h: band_height,
    };
    let expected = [
        (crate::elements::dock::prompt_x(band, renderer.layout.scale) - renderer.layout.pad_x)
            as f32,
        renderer.layout.card_row_y() as f32 - settled_y,
    ];

    renderer.begin_commit(0.0, 7, CommitSource::Dock);

    assert!(
        renderer.commit_active,
        "the legacy dock commit did not animate"
    );
    assert_eq!(renderer.commit_block, 7);
    assert_eq!(
        renderer.commit_from, expected,
        "the default dock no longer uses its measured card-to-row displacement"
    );
}

#[test]
fn default_commit_handoff_preserves_the_legacy_candidate_rule() {
    assert_eq!(
        commit_handoff(true, Some(7), false, &[7, 8]),
        Some((7, CommitSource::Dock)),
        "the next prompt stole the dock's committed block"
    );
    assert_eq!(
        commit_handoff(true, Some(6), false, &[7]),
        None,
        "a dock flight started for a block the dock never owned"
    );
}

#[test]
fn dockless_commit_handoff_defers_real_scroll_to_the_feed() {
    assert_eq!(
        commit_handoff(false, None, false, &[7]),
        None,
        "a top-grid flight fought the terminal's real upward scroll"
    );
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
        setup.push_str(&format!(
            "
line {line}"
        ));
    }
    setup.push_str("[2J[H]133;A$ ]133;Bok");
    session.term_mut().advance(setup.as_bytes(), 0);
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    let cell = renderer.layout.cell_h;
    let history = renderer.scrollback_lines();
    assert!(
        (1.0..8.0).contains(&history),
        "history was {history}, not shallow"
    );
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
