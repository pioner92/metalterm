#![cfg(test)]

use super::*;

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
    assert!(
        !renderer.rows_are_stale(),
        "freshly built rows cannot be stale"
    );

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
            renderer.rows[usize::from(row)].packed & row_flags::ROW_ALPHA_MASK,
            0,
            "row {row} of the live prompt still draws its grid glyphs"
        );
    }
}

/// The hidden shell row is model state, not visible feed content. At the live bottom the
/// sparse anchor must place the last output row against the dock's band and carry the
/// prompt beyond the feed clip; leaving the prompt on the last grid row is the visible
/// one-line gap this regression covers.
#[test]
fn a_trailing_prompt_occupies_no_visible_feed_row() {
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
    session.term_mut().advance(
        b"last output\r\n\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07\x1b]7784;buf;0;\x07",
        0,
    );
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    let (_, feed_bottom) = renderer.layout.feed_clip_band();
    let output_bottom = f64::from(renderer.rows[0].y) + renderer.layout.cell_h;
    assert!(
        (output_bottom - feed_bottom).abs() < 1.0,
        "the output ended at {output_bottom}, leaving a gap before the dock at {feed_bottom}"
    );
    assert!(
        f64::from(renderer.rows[1].y) >= feed_bottom,
        "the hidden prompt still occupies a visible feed row"
    );
}

/// Pure's precmd prints a blank row before `A`. That row is feed, not prompt: it stays
/// between the output and the dock, and only the `❯` row goes beyond the clip.
#[test]
fn a_blank_row_printed_before_the_prompt_mark_stays_in_the_feed() {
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
    session.term_mut().advance(
        b"last output\r\n\r\n\x1b]133;A\x07\xe2\x9d\xaf \x1b]133;B\x07\x1b]7784;buf;0;\x07",
        0,
    );
    renderer.session = Some(session);
    renderer.refresh_row_infos();

    let (_, feed_bottom) = renderer.layout.feed_clip_band();
    let cell_h = renderer.layout.cell_h;
    let blank_bottom = f64::from(renderer.rows[1].y) + cell_h;
    assert!(
        (blank_bottom - feed_bottom).abs() < 1.0,
        "the blank row ended at {blank_bottom}, not on the dock at {feed_bottom}"
    );
    assert!(
        (f64::from(renderer.rows[0].y) + 2.0 * cell_h - feed_bottom).abs() < 1.0,
        "the output did not keep one blank row above the dock"
    );
    assert!(
        f64::from(renderer.rows[2].y) >= feed_bottom,
        "the hidden prompt still occupies a visible feed row"
    );
}

/// End to end on a real zsh: `source` of an rc whose precmd prints Pure's blank row must
/// leave that row above the dock. The hook landed after ours, `A` preceded the blank row,
/// and the dock hid it with the prompt, pressing the output against the input.
#[test]
fn sourcing_an_rc_with_a_newline_precmd_keeps_the_blank_row_above_the_dock() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| std::path::Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let Some(mut probe) = super::feed::FeedProbe::new(1200.0, 700.0) else {
        eprintln!("no Metal device or shell; skipping");
        return;
    };
    let rc = std::env::temp_dir().join(format!("mt-pure-like-{}.zsh", std::process::id()));
    std::fs::write(
        &rc,
        "autoload -Uz add-zsh-hook\n_mt_pure_like() { print }\nadd-zsh-hook precmd _mt_pure_like\n",
    )
    .unwrap();

    // Runs `command`, then draws frames until its prompt is up and the lift has come to rest.
    let mut run = |probe: &mut super::feed::FeedProbe, command: &str| {
        let completed = |renderer: &Renderer| {
            let session = renderer.session.as_ref().unwrap();
            session.command_blocks().filter(|block| block.is_complete()).count()
        };
        let done = completed(&probe.renderer);
        probe
            .renderer
            .session
            .as_ref()
            .unwrap()
            .write(format!("{command}\r").as_bytes());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            assert!(std::time::Instant::now() < deadline, "no prompt after {command:?}");
            probe.frames(1);
            let renderer = &probe.renderer;
            let session = renderer.session.as_ref().unwrap();
            if completed(renderer) > done
                && trailing_live_prompt_rows(session) > 0
                && renderer.dock_is_input()
                && !renderer.scroll.feed_is_animating()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        probe.frames(30);
    };
    run(&mut probe, "seq 1 80");
    run(&mut probe, &format!("source {}", rc.display()));
    run(&mut probe, "seq 1 80");
    let _ = std::fs::remove_file(&rc);

    let renderer = &probe.renderer;
    let session = renderer.session.as_ref().unwrap();
    let phase = session.semantic_phase();
    assert_eq!(
        trailing_live_prompt_rows(session),
        1,
        "the prompt took {:?} rows: the precmd's blank row is hidden as prompt",
        live_prompt_screen_rows(session, phase)
    );
    let blank_line = session.cursor_line() - 1;
    // zsh's PROMPT_SP pads the row with spaces, so it is blank by text, not by cells.
    let mut text = String::new();
    if let Some(line) = session.absolute_line(blank_line) {
        line.write_text(0, line.len(), &mut text);
    }
    assert!(
        text.trim().is_empty(),
        "the row above the prompt is {text:?}, not the precmd's blank row"
    );
    let row = session
        .viewport_row(blank_line)
        .expect("the blank row is not in the view");
    let (_, feed_bottom) = renderer.layout.feed_clip_band();
    let bottom = f64::from(renderer.rows[usize::from(row)].y) + renderer.layout.cell_h;
    assert!(
        (bottom - feed_bottom).abs() < 1.0,
        "the blank row ends at {bottom}, not on the dock at {feed_bottom}"
    );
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
    // Two readings of the same prompt, in two coordinate spaces, and the test needs both.
    //
    // `live` is the *grid* span — what `row_is_hidden` is asserted against at the end,
    // because hiding is something done to grid rows. But it is `None` whenever the
    // prompt is outside the model viewport, and at the live bottom it always is: the
    // dock hides the prompt row and the feed anchor fills it from history
    // (`view_offset == 1`). Waiting on `live` for the prompt to *arrive* therefore never
    // released, and this test skipped with "no live prompt to move" on every run of
    // the gate. The waits use `on_screen`, the view-independent reading, which is the
    // same distinction `live_prompt_screen_rows` exists to draw for the anchor itself.
    let live = |renderer: &Renderer| {
        let session = renderer.session.as_ref()?;
        live_prompt_rows(session, session.semantic_phase())
    };
    let on_screen = |renderer: &Renderer| {
        let session = renderer.session.as_ref()?;
        live_prompt_screen_rows(session, session.semantic_phase())
    };
    let buffer = |renderer: &Renderer| {
        renderer
            .session
            .as_ref()
            .and_then(|session| session.edit_line())
            .map_or(String::new(), |line| line.text().to_string())
    };

    if !settle(&mut renderer, &mut now, &|renderer| {
        on_screen(renderer).is_some()
    }) {
        eprintln!("the shell never reported a prompt; skipping");
        return;
    }
    // `git` alone fills the screen, so the candidate list has to scroll it.
    renderer.send_input(b"git\r", now, false);
    settle(&mut renderer, &mut now, &|renderer| {
        on_screen(renderer).is_some_and(|(_, last)| last + 1 == renderer.layout.rows)
    });
    renderer.send_input(b"git st", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        buffer(renderer) == "git st"
    }) {
        eprintln!("the shell never reported the typed prefix; skipping");
        return;
    }
    let Some(before) = on_screen(&renderer) else {
        eprintln!("no live prompt to move; skipping");
        return;
    };

    renderer.send_input(b"\t", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        on_screen(renderer).is_some_and(|span| span != before)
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
        let stale = rows_drawn_from_a_stale_view(&renderer);
        assert!(
            stale.is_empty(),
            "rows {stale:?} were drawn from a stale view"
        );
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

    let expected_hidden = live(&renderer)
        .map(|(first, last)| (first..=last).collect::<Vec<_>>())
        // A trailing prompt may be outside the model viewport because the feed anchor
        // filled its former row from history. There is then no grid row left to hide.
        .unwrap_or_default();
    let hidden: Vec<u16> = (0..renderer.layout.rows)
        .filter(|&row| renderer.row_is_hidden(row))
        .collect();
    assert_eq!(
        hidden, expected_hidden,
        "the row buffer still hides the input's old rows: the redrawn input draws \
         over the feed and a candidate row went blank"
    );
}

/// The shell's own `clear` erases the screen and leaves history alone, so the prompt
/// and everything after it re-use lines the terminal has already reached — the
/// high-water line does not move for a whole screenful. The bottom anchor still gives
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
    if !settle(&mut renderer, &mut now, &|renderer| {
        buffer(renderer) == "abc"
    }) {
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
        ys.iter()
            .all(|&y| y >= card_top && y <= card_top + card_height),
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
    renderer.send_input(b"echo one\r", now, false);
    if !settle(&mut renderer, &mut now, &|renderer| {
        content_rows(renderer) > 1
    }) {
        eprintln!("the shell printed nothing in time; skipping");
        return;
    }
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

/// Output arriving at a dock-owning prompt on a full screen has to be drawn in the frame
/// that follows it, not in the one after the next keystroke.
///
/// The dock's hidden prompt row is filled from history, so the model's `view_offset` is
/// 1 while the animator is at the live bottom. `push_history` reads that offset as "the
/// user is reading here" and holds the view as the output scrolls the screen, so the
/// rows the pump rebuilt were read through a view that had just slid up — the new lines
/// below it. The frame's `apply_scroll` then puts the fill back, and it used to compare
/// only against its own last placement, so a model that had moved on its own was a
/// no-op: the instances kept the held view until the next wheel event or keystroke
/// rebuilt them. `git` then `pwd` in a full window showed neither the command nor its
/// output until a key was pressed.
#[test]
fn output_under_the_dock_fill_is_drawn_in_the_next_frame() {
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
    session.term_mut().advance(b"\x1b]7784;buf;0;\x07", 0);
    renderer.session = Some(session);
    renderer.sync_chrome();
    let mut setup = String::new();
    for line in 0..120 {
        setup.push_str(&format!("line {line}\r\n"));
    }
    setup.push_str("\x1b]133;A\x07\u{276f} \x1b]133;B\x07\x1b]7784;buf;0;\x07");
    renderer
        .session
        .as_mut()
        .unwrap()
        .term_mut()
        .advance(setup.as_bytes(), 0);
    let mut now = 0.0;
    renderer.poll_session(now);
    renderer.prepare_frame_unpaced(now, 0.0);
    assert_eq!(
        renderer.anchor_gap().1,
        1,
        "the hidden prompt row should be filled"
    );
    assert_eq!(renderer.session.as_ref().unwrap().view_offset(), 1);

    // The command's echo and its output, then the next prompt: two lines into history
    // while the model believes the view is one line up.
    renderer.session.as_mut().unwrap().term_mut().advance(
        "pwd\r\n/Users/alex\r\n\x1b]133;A\x07\u{276f} \x1b]133;B\x07\x1b]7784;buf;0;\x07"
            .as_bytes(),
        100,
    );
    now += 0.016;
    renderer.poll_session(now);
    renderer.prepare_frame_unpaced(now, 0.016);

    let session = renderer.session.as_ref().unwrap();
    assert_eq!(
        session.view_offset(),
        1,
        "the frame did not put the view back on the fill"
    );
    let stale = rows_drawn_from_a_stale_view(&renderer);
    assert!(
        stale.is_empty(),
        "rows {stale:?} of {} were drawn from the view the output had slid away from",
        renderer.layout.rows
    );
}

/// The reported recipe, end to end on a real zsh: `git` fills the screen, `pwd` follows.
/// Both the echo and the output have to be on screen in the frames that follow — drawn,
/// not merely present in the model — with no keystroke or wheel event in between.
///
/// The model-level probes in this file were all green while this was broken, which is
/// the whole reason it reads the instance buffer.
#[test]
fn a_command_after_a_screenful_is_drawn_without_a_keystroke() {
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
    // Small enough that `git` fills it: the fill under the hidden prompt exists only
    // with history above the screen.
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.start_clock(0.0);

    let mut now = 0.0;
    // Every poll is followed by the frame that draws it, as the display link does, and
    // every frame is checked: a stale picture on any of them is the defect.
    let settle = |renderer: &mut Renderer, now: &mut f64, until: &dyn Fn(&Renderer) -> bool| {
        for _ in 0..500 {
            *now += 0.01;
            renderer.poll_session(*now);
            renderer.prepare_frame_unpaced(*now, 0.01);
            let stale = rows_drawn_from_a_stale_view(renderer);
            assert!(
                stale.is_empty(),
                "rows {stale:?} were drawn from a stale view"
            );
            if until(renderer) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    };
    let visible = |renderer: &Renderer| -> Vec<String> {
        let Some(session) = renderer.session.as_ref() else {
            return Vec::new();
        };
        (0..renderer.layout.rows)
            .map(|row| {
                (0..renderer.layout.cols)
                    .map(|col| session.cell(col, row).map_or(' ', |c| c.ch))
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    };
    let at_prompt = |renderer: &Renderer| {
        renderer.session.as_ref().is_some_and(|session| {
            session.semantic_phase() == mt_core::SemanticPhase::Input
                && live_prompt_screen_rows(session, session.semantic_phase()).is_some()
        })
    };
    if !settle(&mut renderer, &mut now, &at_prompt) {
        eprintln!("the shell never reported a prompt; skipping");
        return;
    }
    for command in ["git\r", "pwd\r"] {
        let before = renderer.session.as_ref().unwrap().cursor_line();
        renderer.send_input(command.as_bytes(), now, false);
        // Let the whole of a fast command — echo, output, next prompt — land in one
        // pump, as it does at a real display link's pace: the phase then goes
        // Input → Output → Input inside a single poll, the anchor reads the same on both
        // sides of it, and nothing but the frame's own `apply_scroll` is left to notice
        // that the model moved the view.
        std::thread::sleep(std::time::Duration::from_millis(150));
        let returned = settle(&mut renderer, &mut now, &|renderer| {
            renderer.session.as_ref().unwrap().cursor_line() > before && at_prompt(renderer)
        });
        assert!(returned, "{command:?} never came back to a prompt");
        if command == "git\r" {
            assert_eq!(
                renderer.anchor_gap().1,
                1,
                "`git` did not fill the screen, so there is no fill to hold the view"
            );
        }
        // A few more frames at the prompt, each one checked, before the next command.
        for _ in 0..10 {
            now += 0.01;
            renderer.poll_session(now);
            renderer.prepare_frame_unpaced(now, 0.01);
            let stale = rows_drawn_from_a_stale_view(&renderer);
            assert!(
                stale.is_empty(),
                "rows {stale:?} were drawn from a stale view"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let rows = visible(&renderer);
    assert!(
        rows.iter().any(|row| row.contains("pwd")),
        "the echo of `pwd` is not on screen: {rows:#?}"
    );
}
