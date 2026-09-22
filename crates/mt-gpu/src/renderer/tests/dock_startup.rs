#![cfg(test)]

//! The input dock's startup lifecycle: what the band shows before the shell's first
//! edit-line report, and what that report is allowed to change.

use super::*;

/// How many glyphs the dock drew in the prompt's accent and in §6's hint colour.
///
/// Read by colour rather than by codepoint: the chevron is the only accent run in the
/// band and the hint is the only `placeholder()` one, and both tokens are exactly what
/// the design names them by — a test that matched `\u{276f}` would pass on a hint drawn
/// in the wrong tier.
fn chevron_and_hint(renderer: &Renderer) -> (usize, usize) {
    let count = |colour: u32| {
        renderer
            .top
            .glyphs
            .iter()
            .filter(|glyph| glyph.color == colour)
            .count()
    };
    (
        count(Role::Accent.color(&renderer.theme)),
        count(renderer.theme.placeholder()),
    )
}

#[test]
fn the_pending_dock_is_drawn_before_a_session_and_activation_cannot_regrid_it() {
    // A headless builder has no Metal device, and that is the only prerequisite either test
    // in this file may skip for. Everything past it — the renderer, the probe pty — is the
    // product's to provide, and a skip there would leave these assertions silently unrun.
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut renderer =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the renderer did not open");
    renderer.dock_startup = DockStartupState::Pending;
    renderer.resize(1200.0, 700.0, 2.0);

    assert!(renderer.session.is_none());
    assert!(
        renderer.layout.chrome.dock,
        "the first layout omitted the dock"
    );
    let rows = renderer.layout.rows;
    let atlas = Rc::clone(&renderer.atlas_handle.atlas);
    {
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 0.0);
    }
    assert!(
        renderer.dock_geometry.is_some(),
        "the pending band was reserved but its input surface was invisible"
    );
    // The whole empty prompt, not only the band it sits in. Withholding the chevron and
    // the hint until the shell's first report is what left a new tab showing a bare caret
    // in an empty band for as long as zsh took to start — measured at 677 ms, with the
    // chevron, the hint and the status bar's path all arriving inside one frame of each
    // other. See `the_first_edit_line_report_changes_nothing_in_an_empty_dock`.
    let (chevron, hint) = chevron_and_hint(&renderer);
    assert_eq!(chevron, 1, "the predicted dock drew no prompt chevron");
    // Every character of the hint but its spaces, which rasterize nothing.
    assert_eq!(
        hint,
        crate::elements::dock::PLACEHOLDER
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .count(),
        "the predicted dock drew no hint, or a clipped one"
    );
    assert!(
        renderer.cursor_quad().is_some(),
        "the pending input surface did not carry the shared caret"
    );

    renderer.dock_startup = DockStartupState::Active;
    assert!(renderer.chrome_wanted().dock);
    assert!(
        !renderer.sync_chrome(),
        "Pending to Active changed columns instead of only readiness"
    );
    assert_eq!(renderer.layout.rows, rows);
}

/// The first edit-line report is **readiness, not content**: at a fresh prompt the buffer
/// it announces is empty, so there is nothing for it to add and nothing on screen may
/// move. This is the assertion the 677 ms pop-in failed — and it fails on more than the
/// glyphs. The old `Pending` branch also returned `row_h: cell_h` and an un-centred
/// `row_top`, so activation shrank the caret to `0.8 · cell_h` and dropped it half the
/// difference: a caret that visibly changed height and place at the same instant the
/// chevron and the hint appeared, which is what the report read as a flash.
#[test]
fn the_first_edit_line_report_changes_nothing_in_an_empty_dock() {
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut renderer =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the renderer did not open");
    renderer.dock_startup = DockStartupState::Pending;
    renderer.resize(1200.0, 700.0, 2.0);

    let atlas = Rc::clone(&renderer.atlas_handle.atlas);
    {
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 0.0);
    }
    let predicted_glyphs = renderer.top.glyphs.clone();
    let predicted_shapes = renderer.top.shapes.clone();
    let predicted_geometry = renderer
        .dock_geometry
        .expect("the predicted dock reserved no input surface");
    let predicted_caret = renderer
        .cursor_quad()
        .expect("the predicted dock carried no caret");

    // `spawn_probe` is `/bin/cat`: no prompt, no OSC of its own, and none of a real zsh's
    // startup, which is all this test needs — the report below is injected straight into the
    // parser. It also keeps a second real zsh out of this binary, where `FeedProbe` pumps
    // frames until its own shell's prompt settles.
    // Not a skip: `/bin/cat` under a pty has no prerequisite the way a Metal device or a
    // login shell does, so a failure here is the product's, and skipping would leave this
    // test's geometry and caret assertions silently unrun.
    let mut session = mt_core::Session::spawn_probe(renderer.win_size(), renderer.theme)
        .expect("the probe pty did not open");
    // The prompt and zsh's own "the buffer is empty" report — the exact pair that carries
    // a fresh prompt from `Pending` to `Active`.
    // Output first, then the prompt: at every prompt but the very first there is already
    // something on the screen, and the hint belongs there — the dock *is* the input. A rule
    // that looked at the screen without asking whether the dock owns input would pass a
    // fixture with a clean screen and fail every real prompt after the first command.
    session.term_mut().advance(
        b"out\r\n\x1b]133;A\x07\x1b]133;B\x07\x1b]7784;buf;0;;\x07",
        0,
    );
    assert!(
        session.content_rows() > 0,
        "the fixture left an empty screen, so it does not test the prompt-over-output case"
    );
    renderer.session = Some(session);
    renderer.dock_startup = DockStartupState::Active;
    assert!(
        renderer.dock_is_input(),
        "an empty edit-line report did not make the dock the input surface"
    );
    // C2: the rows were built while the dock did not own input. Rebuild them the way the
    // frame does, so `draw_input_dock`'s own assertion is testing the dock rather than
    // this test's setup.
    renderer.refresh_row_infos();
    renderer.top.clear();
    {
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 0.0);
    }

    assert_eq!(
        renderer.top.glyphs, predicted_glyphs,
        "the shell's first report changed what the empty dock draws"
    );
    assert_eq!(
        renderer.top.shapes, predicted_shapes,
        "the shell's first report changed the dock's band or its hairline"
    );
    assert_eq!(
        renderer
            .dock_geometry
            .expect("the active dock reserved no input surface"),
        predicted_geometry,
        "the predicted dock published geometry the activated dock then contradicted"
    );
    let caret = renderer
        .cursor_quad()
        .expect("the active dock carried no caret");
    // Origin and size only: the colour's alpha is the blink's business, and the blink is
    // measured from a clock neither of these two draws advanced.
    assert_eq!(
        (caret.origin, caret.size),
        (predicted_caret.origin, predicted_caret.size),
        "the caret changed place or height when the shell's first report landed"
    );
}

/// §6's hint claims the dock is where to type, and while the startup prediction is still
/// unconfirmed that is not always true: a `.zshrc` that asks something — an ssh passphrase,
/// any `read` — owns the keyboard, and the dock used to invite input over it anyway.
/// Measured with a `ZDOTDIR` fixture: `Enter passphrase for id_ed25519:` on the grid and
/// `❯ type a command · help` in the band beneath it, for the whole read.
///
/// Four states in one test, because each one kills a rule that would otherwise look right:
/// a live session over an empty screen keeps the hint (so "there is a session" is not the
/// rule), ink takes it away, and **a `clear` does not bring it back** (so reading
/// `content_rows` directly is not the rule either — it returns to zero on `Screen::clear`,
/// on an erase that empties the last inked row, and on alternate-screen entry, which would
/// blink the hint back on: the very defect this file exists to prevent).
///
/// The chevron, the band and the caret stay throughout — they are the surface, and
/// withdrawing them would regrid the child and move the caret.
#[test]
fn the_hint_stays_away_from_a_screen_the_shell_has_already_printed_on() {
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut renderer =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the renderer did not open");
    renderer.dock_startup = DockStartupState::Pending;
    renderer.resize(1200.0, 700.0, 2.0);
    let atlas = Rc::clone(&renderer.atlas_handle.atlas);

    // 1. A live session that has not printed anything. The prediction is exactly as good as
    //    it is before the PTY exists, so the hint belongs here.
    let session = mt_core::Session::spawn_probe(renderer.win_size(), renderer.theme)
        .expect("the probe pty did not open");
    assert_eq!(session.content_rows(), 0, "the probe shell printed something");
    renderer.session = Some(session);
    assert!(renderer.dock_startup.pending() && !renderer.dock_is_input());
    let draw = |renderer: &mut Renderer| {
        renderer.top.clear();
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 0.0);
    };
    draw(&mut renderer);
    let (chevron, hint) = chevron_and_hint(&renderer);
    assert_eq!(chevron, 1, "the empty screen lost its chevron");
    assert!(hint > 0, "a live session over an empty screen lost its hint");
    let geometry = renderer.dock_geometry.expect("no input surface");
    let caret = renderer.cursor_quad().expect("no caret");
    let caret = (caret.origin, caret.size);

    // 2. The fixture, as the parser sees it: a question printed before the shell ever
    //    reaches a prompt, so no OSC 133 and no edit-line report.
    renderer
        .session
        .as_mut()
        .expect("session")
        .term_mut()
        .advance(b"Enter passphrase for id_ed25519: ", 0);
    assert!(
        renderer.session.as_ref().expect("session").content_rows() > 0,
        "the fixture printed nothing, so it tests nothing"
    );
    draw(&mut renderer);
    let (chevron, hint) = chevron_and_hint(&renderer);
    assert_eq!(chevron, 1, "the dock dropped its chevron with the hint");
    assert_eq!(
        hint, 0,
        "the dock invited a command over a screen the shell was already using"
    );

    // 3. The same startup file clearing up after itself — `echo …; clear`, a motd, a
    //    spinner. The screen is empty again and the prediction is no better than it was.
    renderer
        .session
        .as_mut()
        .expect("session")
        .term_mut()
        .advance(b"\x1b[2J\x1b[H", 0);
    assert_eq!(
        renderer.session.as_ref().expect("session").content_rows(),
        0,
        "the clear left ink behind, so this state is not the one under test"
    );
    draw(&mut renderer);
    let (chevron, hint) = chevron_and_hint(&renderer);
    assert_eq!(chevron, 1, "the cleared screen lost its chevron");
    assert_eq!(
        hint, 0,
        "a `clear` inside the startup file blinked the hint back on"
    );

    // 4. Nothing in the band moved through any of it.
    assert_eq!(
        renderer.dock_geometry.expect("no input surface"),
        geometry,
        "withholding the hint moved the input surface"
    );
    let now = renderer.cursor_quad().expect("no caret");
    assert_eq!(
        (now.origin, now.size),
        caret,
        "withholding the hint moved the caret"
    );
}

/// The shell's own prompt is ink too, and it is the ink the prediction promised: OSC 133 A
/// lands with it, and the edit-line report follows from `zle-line-init` one write later.
/// A rule that only asked "is there anything on the screen" would blink the hint off for
/// whatever frames fall between those two writes — at every startup, on a shell whose hook
/// chain is long enough to split them.
#[test]
fn the_shells_own_prompt_does_not_take_the_hint_away() {
    let Some(ctx) = gpu_context_or_skip() else {
        return;
    };
    let mut renderer =
        Renderer::new(std::rc::Rc::clone(&ctx), 2.0).expect("the renderer did not open");
    renderer.dock_startup = DockStartupState::Pending;
    renderer.resize(1200.0, 700.0, 2.0);

    let mut session = mt_core::Session::spawn_probe(renderer.win_size(), renderer.theme)
        .expect("the probe pty did not open");
    // The prompt, announced and drawn, with no report yet — the gap this test is about.
    session
        .term_mut()
        .advance("\u{1b}]133;A\u{7}\u{276f} ".as_bytes(), 0);
    assert_eq!(session.semantic_phase(), mt_core::SemanticPhase::Prompt);
    assert!(session.content_rows() > 0);
    assert!(session.edit_line().is_none());
    renderer.session = Some(session);
    assert!(renderer.dock_startup.pending() && !renderer.dock_is_input());

    let atlas = Rc::clone(&renderer.atlas_handle.atlas);
    {
        let mut atlas = atlas.borrow_mut();
        renderer.draw_input_dock(&mut atlas, 0.0);
    }
    let (chevron, hint) = chevron_and_hint(&renderer);
    assert_eq!(chevron, 1, "the announced prompt lost the dock's chevron");
    assert!(
        hint > 0,
        "the shell's own promised prompt took the hint away, so the hint blinks off \
         between the prompt write and the edit-line report"
    );
}
