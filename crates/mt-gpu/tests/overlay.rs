//! The overlay end to end, through a real `Renderer`: keys in, state and file out.
//!
//! The unit tests in `overlay::palette` cover the model. What only shows up here is the
//! wiring — that a key reaches the model, that the action it produces reaches the
//! renderer, and that the renderer's own state moves. Everything above this is
//! `mt-shell` turning an `NSEvent` into a [`Key`], which needs a window.
//!
//! Its own test binary, and one process, because it points `XDG_CONFIG_HOME` at a temp
//! directory: the settings file is real, and a test must never write the developer's.

use std::rc::Rc;

use mt_gpu::overlay::{self, Key, KeyOutcome, Mods};
use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

/// The config directory is process-global, so the tests that write one take turns.
static CONFIG: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held for the length of a test: while it lives, `XDG_CONFIG_HOME` is this test's.
struct Harness {
    renderer: Renderer,
    /// Kept so a test can build a second renderer the way a second tab is built — same
    /// device, same pipelines, same atlas.
    ctx: Rc<GpuContext>,
    settings: std::path::PathBuf,
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// Redirects the config directory, builds a renderer against it, and hands back both.
///
/// Returns `None` where there is no Metal device, like every other test in this crate.
fn harness(name: &str) -> Option<Harness> {
    let guard = CONFIG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("mt-overlay-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;
    // SAFETY: the lock above makes this the only thread reading or writing the variable
    // for as long as the returned harness is alive.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
    // The store is loaded once and shared. Without this the second test in the binary
    // would be handed the first test's file, because the redirect above came too late.
    mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::load());

    let ctx = GpuContext::new(DRAWABLE_FORMAT).ok()?;
    let renderer = Renderer::new(Rc::clone(&ctx), 2.0).ok()?;
    Some(Harness {
        renderer,
        ctx,
        settings: dir.join("metalterm/settings.toml"),
        _guard: guard,
    })
}

fn type_query(renderer: &mut Renderer, text: &str) {
    for c in text.chars() {
        let (outcome, _) = renderer.overlay_key(Key::Char(c), Mods::default(), 0.0);
        assert_eq!(outcome, KeyOutcome::Consumed, "the palette dropped `{c}`");
    }
}

/// Two terminals are two `Renderer`s and one `Settings`. Before this, each held its own
/// copy and only the one-second `mtime` poll brought them together — which made "settings
/// belong to the application" true only on a delay, and only if the file round-tripped.
#[test]
fn two_renderers_share_one_settings() {
    let Some(Harness {
        mut renderer, ctx, ..
    }) = harness("shared")
    else {
        eprintln!("no Metal device; skipping");
        return;
    };
    // Same context, as a second tab is: shared device, pipelines and atlas.
    let second = Renderer::new(Rc::clone(&ctx), 2.0).expect("second renderer");

    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "use ember");
    renderer.overlay_key(Key::Enter, Mods::default(), 0.0);

    // No file poll, no reload: the second renderer is reading the same object.
    let store = mt_gpu::settings_store::shared();
    let value = store.borrow().get(mt_core::Field::Theme);
    assert_eq!(
        value.as_text(),
        Some("ember"),
        "the write did not reach the shared store"
    );
    drop(second);
}

/// §4's palette row still opens the screen — that requirement is the whole reason the
/// screen was an overlay in the first place. It comes back as a `ShellAction` now, because
/// opening a window is something only the window layer can do.
#[test]
fn the_palette_asks_the_window_to_open_settings() {
    let Some(Harness { mut renderer, .. }) = harness("opensettings") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "open settings");
    let (outcome, shell) = renderer.overlay_key(Key::Enter, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    assert_eq!(
        shell,
        Some(overlay::ShellAction::OpenSettings),
        "the palette handled it itself instead of asking the window"
    );
}

/// A change made in one screen reaches another terminal without the file poll. The poll
/// still exists for `$EDITOR` (§7); it is no longer how the app talks to itself.
///
/// The adoption is whole-file rather than per-field because `⌘⇧R` moves a whole section at
/// once, and because `apply_all_settings` is the path that honours `env_override`.
#[test]
fn a_change_is_reported_for_broadcast() {
    let Some(Harness {
        mut renderer, ctx, ..
    }) = harness("broadcast")
    else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut second = Renderer::new(Rc::clone(&ctx), 2.0).expect("second renderer");
    assert_eq!(second.theme.key, mt_core::theme::DEFAULT_THEME_KEY);

    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "use ember");
    renderer.overlay_key(Key::Enter, Mods::default(), 0.0);

    assert!(
        renderer.took_setting_change(),
        "the change was not reported for broadcast"
    );
    assert!(
        !renderer.took_setting_change(),
        "a change must be reported once, not on every frame"
    );

    second.adopt_all_settings();
    assert_eq!(second.theme.key, "ember", "the broadcast did not land");
}

/// The first tab to notice a `$EDITOR` write advances the process-wide file stamp. It
/// must request the same broadcast as an in-app edit, or every later tab sees the stamp
/// as already handled and keeps its old live state and cached keyboard policy.
#[test]
fn an_external_edit_is_reported_once_for_all_tabs_to_adopt() {
    let Some(Harness {
        mut renderer,
        ctx,
        settings: path,
        ..
    }) = harness("external-broadcast")
    else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let mut second = Renderer::new(Rc::clone(&ctx), 2.0).expect("second renderer");
    std::fs::create_dir_all(path.parent().expect("settings parent")).expect("create config dir");
    std::fs::write(
        &path,
        "[appearance]\ntheme = \"ember\"\n\n[keyboard]\nleft_option = \"native\"\n",
    )
    .expect("write external settings");

    renderer.poll_session(1.0);
    assert_eq!(
        renderer.theme.key, "ember",
        "the observing tab did not reload"
    );
    assert!(
        renderer.took_setting_change(),
        "the reload requested no broadcast"
    );
    assert!(
        !renderer.took_setting_change(),
        "one reload requested two broadcasts"
    );
    assert_ne!(
        second.theme.key, "ember",
        "the fixture adopted without a broadcast"
    );

    second.adopt_all_settings();
    assert_eq!(
        second.theme.key, "ember",
        "the peer did not adopt the shared document"
    );
    assert_eq!(
        mt_gpu::settings_store::shared()
            .borrow()
            .get(mt_core::Field::LeftOption)
            .as_text(),
        Some("native"),
        "the same document lost the keyboard setting",
    );
}

/// The whole loop: `⌘⇧P`, type, `⏎` — the palette runs the command, the renderer's live
/// state moves, and the file records it. No Save button was pressed because there is not
/// one, by design.
#[test]
fn running_a_theme_command_applies_it_and_writes_the_file() {
    let Some(Harness {
        mut renderer,
        settings: path,
        ..
    }) = harness("theme")
    else {
        eprintln!("no Metal device; skipping");
        return;
    };
    // Read, not hardcoded: this build ships Palenight by explicit request, and a test
    // that pins a literal here is how the settings screen came to silently retheme.
    let shipped = mt_core::theme::DEFAULT_THEME_KEY;
    assert_eq!(renderer.theme.key, shipped, "the shipped default");

    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    assert!(renderer.overlay_has_focus());

    type_query(&mut renderer, "use ember");
    let (outcome, shell) = renderer.overlay_key(Key::Enter, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    assert!(
        shell.is_none(),
        "a theme change needs nothing from the window"
    );

    assert_eq!(
        renderer.theme.key, "ember",
        "the palette did not apply the theme"
    );
    let written = std::fs::read_to_string(&path).expect("the settings file was not written");
    assert!(
        written.contains("theme = \"ember\""),
        "the file did not record the change: {written}"
    );

    // §6.2: `⏎` closes behind the command.
    assert!(!renderer.overlay_has_focus());
}

/// `⌘⏎` runs and keeps the palette open — the repeatable-action case.
#[test]
fn command_return_keeps_the_palette_open() {
    let Some(Harness { mut renderer, .. }) = harness("keepopen") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "toggle decay");
    let mods = Mods {
        command: true,
        ..Mods::default()
    };
    let (outcome, _) = renderer.overlay_key(Key::Enter, mods, 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    assert!(
        renderer.overlay_has_focus(),
        "⌘⏎ closed the palette; it is the one key that must not"
    );
}

/// A command the window owns comes back to the caller rather than being run here.
#[test]
fn a_shell_command_is_handed_back_to_the_window() {
    let Some(Harness { mut renderer, .. }) = harness("shell") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "find in output");
    let (_, shell) = renderer.overlay_key(Key::Enter, Mods::default(), 0.0);
    assert_eq!(shell, Some(overlay::ShellAction::ShowFind));
}

/// `esc` closes and changes nothing — acceptance criterion 1, at the seam where it can
/// actually be checked without a pty.
#[test]
fn escape_leaves_no_trace() {
    let Some(Harness {
        mut renderer,
        settings: path,
        ..
    }) = harness("escape")
    else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let theme = renderer.theme.key;
    let flags = renderer.flags_mask;

    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "use abyss");
    let (outcome, shell) = renderer.overlay_key(Key::Escape, Mods::default(), 0.0);

    assert_eq!(
        outcome,
        KeyOutcome::Consumed,
        "esc must not reach the session"
    );
    assert!(shell.is_none());
    assert_eq!(renderer.theme.key, theme);
    assert_eq!(renderer.flags_mask, flags);
    assert!(!path.exists(), "esc wrote to the settings file");
}

/// §6.2: an unhandled chord closes the palette *and* is delivered to the session.
#[test]
fn an_unhandled_chord_reaches_the_session() {
    let Some(Harness { mut renderer, .. }) = harness("chord") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    let mods = Mods {
        control: true,
        ..Mods::default()
    };
    let (outcome, _) = renderer.overlay_key(Key::Char('c'), mods, 0.0);
    assert_eq!(outcome, KeyOutcome::PassThrough);
    assert!(!renderer.overlay_has_focus());
}

/// The panel's text has to reach the GPU on a terminal that has nothing else to say.
///
/// The glyph table is shared by the cell pass and the UI-text pass, and it used to be
/// uploaded only when a grid row was dirty. Opening `⌘⇧P` on a quiet session rasterises
/// five new faces into the atlas and touches no row — so the table never caught up, and
/// the panel drew its shapes and none of its glyphs. Intermittent, because it depended on
/// whether the grid happened to be dirty for that slot.
#[test]
fn a_panel_opened_on_a_quiet_terminal_gets_its_glyphs() {
    let Some(Harness { mut renderer, .. }) = harness("glyphs") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    // Let every slot go quiet: after this nothing in the grid is dirty.
    let mut now = 0.0;
    for _ in 0..8 {
        now += 1.0 / 60.0;
        renderer.pacer.note_activity(now);
        renderer.prepare_frame(now, 1.0 / 60.0);
    }

    renderer.toggle_overlay(overlay::Kind::Palette, now);
    // Slot 0 throughout: the ring advances in `encode_frame`, which needs a drawable, so
    // a test that only prepares stays on the slot it started on. That is the slot the
    // uploads went to, and the one the assertion has to be about.
    for _ in 0..8 {
        now += 1.0 / 60.0;
        renderer.pacer.note_activity(now);
        renderer.prepare_frame(now, 1.0 / 60.0);
        let (needed, uploaded) = renderer.overlay_glyph_coverage(0);
        assert!(needed > 0, "the palette built no text at all");
        assert!(
            uploaded >= needed,
            "the slot holds {uploaded} glyph-table entries but the panel refers to \
             {needed} — its text will not draw"
        );
    }
}

/// The chrome layer survives an open panel.
///
/// `Overlay::build` cleared the `DrawList` it was handed. That list is `self.top`, which
/// `rebuild_overlay_layer` has already cleared itself and then drawn §4's header band, the
/// status bar and the input dock into — so from the frame a panel became visible, all
/// three were wiped and the window showed a panel floating over a bare feed. Closed, the
/// chrome was fine, because `build` is only called while the overlay is visible; that is
/// why it survived every test in this file.
///
/// The closed reading is the positive control METHOD §6 asks for: on a theme with a
/// material `draw_header_rule` returns early and the band is pass 0's, so a bare
/// "the band is there with a panel open" could pass by never having been there at all.
#[test]
fn an_open_panel_leaves_the_chrome_alone() {
    let Some(Harness { mut renderer, .. }) = harness("chrome") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);

    let mut now = 0.0;
    let settle = |renderer: &mut Renderer, now: &mut f64| {
        for _ in 0..8 {
            *now += 1.0 / 60.0;
            renderer.pacer.note_activity(*now);
            renderer.prepare_frame(*now, 1.0 / 60.0);
        }
    };

    settle(&mut renderer, &mut now);
    assert!(
        renderer.header_band_drawn(),
        "the control failed: no header band with every panel closed, so this test could \
         not have caught the panel clearing it"
    );

    // Both panels, because they reach `build` by different routes — the palette scrims
    // and the find panel deliberately does not (§7), and the clear was before that branch.
    for kind in [overlay::Kind::Palette, overlay::Kind::Find] {
        renderer.toggle_overlay(kind, now);
        settle(&mut renderer, &mut now);
        assert!(
            renderer.header_band_drawn(),
            "{kind:?} on screen took the header band with it — and the status bar and the \
             input dock are drawn into the same list"
        );
        renderer.toggle_overlay(kind, now);
        settle(&mut renderer, &mut now);
        assert!(
            renderer.header_band_drawn(),
            "{kind:?} closed and the chrome did not come back"
        );
    }
}

/// `⌘K` takes the screen and the scrollback and keeps the prompt row — and, unlike the
/// palette row behind the same action, it does it on the first press.
#[test]
fn clearing_drops_the_scrollback_and_keeps_the_prompt() {
    let Some(Harness { mut renderer, .. }) = harness("clear") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    renderer.send_input(b"printf 'line\\n%.0s' $(seq 1 120)\r", 0.0, false);

    let mut now = 0.0;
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

    renderer.clear_screen(now);
    assert_eq!(
        renderer.scrollback_lines(),
        0.0,
        "⌘K left history behind — that is `clear(1)`, not a clear"
    );
    assert!(
        renderer.is_at_bottom(),
        "the viewport was left scrolled back"
    );
}

/// `⌘F` — the whole find loop through the real renderer: open, type, walk, dismiss.
///
/// The design requires every panel shape to restore **the caret column
/// exactly** on `esc`. `Options` is a floating card and satisfies that by never touching
/// the caret at all — which is a claim worth a test, because it stays true only while
/// nothing starts moving it.
#[test]
fn the_find_panel_searches_and_esc_puts_the_caret_back() {
    let Some(mut h) = harness("find") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let r = &mut h.renderer;
    r.toggle_overlay(overlay::Kind::Find, 0.0);
    assert_eq!(r.overlay_kind(), overlay::Kind::Find);

    // §7: the caret must be exactly where it was, before and after.
    let before = r.cursor_cell();

    type_query(r, "the");
    assert_eq!(
        r.find_panel().query(),
        "the",
        "the panel dropped a character"
    );

    // ⏎ walks; the panel is told where it landed so the counter can say `n/N`.
    let (outcome, _) = r.overlay_key(Key::Enter, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    assert_eq!(r.cursor_cell(), before, "walking a match moved the caret");

    // The three switches are reachable from the keyboard and each re-runs the search.
    let chord = Mods {
        command: true,
        shift: true,
        ..Mods::default()
    };
    assert!(!r.find_panel().options().word);
    r.overlay_key(Key::Char('w'), chord, 0.0);
    assert!(r.find_panel().options().word, "⌘⇧W did not toggle `word`");

    // §7: `esc` closes and puts the caret back on the column it started on.
    let (outcome, _) = r.overlay_key(Key::Escape, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    // `close` starts the fade — the panel is drawn out rather than cut, so `kind` is
    // still `Find` until it lands. What matters here is that it gave the keyboard back.
    assert!(
        !r.overlay_has_focus(),
        "esc left the panel holding the keyboard"
    );
    assert_eq!(r.cursor_cell(), before, "the find panel moved the caret");
    // Closing ends the search session: the next `⌘F` starts with a blank field, and the
    // renderer has no query left whose matches could remain highlighted behind the card.
    assert_eq!(r.find_panel().query(), "", "esc kept the old query");
}
