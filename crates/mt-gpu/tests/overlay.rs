//! The overlay end to end, through a real `Renderer`: keys in, state and file out.
//!
//! The unit tests in `overlay::palette` and `overlay::settings` cover the models. What
//! only shows up here is the wiring — that a key reaches the model, that the action it
//! produces reaches the renderer, and that the renderer's own state moves. Everything
//! above this is `mt-shell` turning an `NSEvent` into a [`Key`], which needs a window.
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
    settings: std::path::PathBuf,
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// Redirects the config directory, builds a renderer against it, and hands back both.
///
/// Returns `None` where there is no Metal device, like every other test in this crate.
fn harness(name: &str) -> Option<Harness> {
    let guard = CONFIG.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("mt-overlay-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;
    // SAFETY: the lock above makes this the only thread reading or writing the variable
    // for as long as the returned harness is alive.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };

    let ctx = GpuContext::new(DRAWABLE_FORMAT).ok()?;
    let renderer = Renderer::new(Rc::clone(&ctx), 2.0).ok()?;
    Some(Harness {
        renderer,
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

/// The whole loop: `⌘⇧P`, type, `⏎` — the palette runs the command, the renderer's live
/// state moves, and the file records it. No Save button was pressed because there is not
/// one (`SETTINGS.md` §1.1).
#[test]
fn running_a_theme_command_applies_it_and_writes_the_file() {
    let Some(Harness {
        mut renderer,
        settings: path,
        ..
    }) = harness("theme") else {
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
    assert!(shell.is_none(), "a theme change needs nothing from the window");

    assert_eq!(renderer.theme.key, "ember", "the palette did not apply the theme");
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
    }) = harness("escape") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let theme = renderer.theme.key;
    let flags = renderer.flags_mask;

    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "use abyss");
    let (outcome, shell) = renderer.overlay_key(Key::Escape, Mods::default(), 0.0);

    assert_eq!(outcome, KeyOutcome::Consumed, "esc must not reach the session");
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

/// `SETTINGS.md` §10: "A Regrid change keeps the caret's row under the caret and does
/// not truncate scrollback."
///
/// Font size is the only Regrid row, and it is the one most likely to be quietly false:
/// it rebuilds the atlas, recomputes the layout — which changes the row count — and tells
/// the child. This drives a real shell, because scrollback only exists once something has
/// scrolled off.
#[test]
fn a_regrid_keeps_the_scrollback_and_the_caret_row() {
    let Some(Harness { mut renderer, .. }) = harness("regrid") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.resize(1200.0, 700.0, 2.0);
    renderer.start_session();
    if renderer.startup_error.is_some() {
        eprintln!("no shell; skipping");
        return;
    }
    // Enough lines to push some off the top of a ~28-row grid.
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
    let history = renderer.scrollback_lines();
    if history <= 0.0 {
        eprintln!("the shell produced no scrollback in time; skipping");
        return;
    }
    let caret = renderer.cursor_cell().1;

    renderer.set_font_size(13.0);
    renderer.poll_session(now + 0.1);

    assert!(
        renderer.scrollback_lines() >= history,
        "the regrid truncated scrollback: {history} lines before, {} after",
        renderer.scrollback_lines()
    );
    assert_eq!(
        renderer.cursor_cell().1,
        caret,
        "the regrid moved the row the caret was on"
    );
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
        renderer.prepare_frame(now, 1.0 / 60.0);
    }

    renderer.toggle_overlay(overlay::Kind::Palette, now);
    // Slot 0 throughout: the ring advances in `encode_frame`, which needs a drawable, so
    // a test that only prepares stays on the slot it started on. That is the slot the
    // uploads went to, and the one the assertion has to be about.
    for _ in 0..8 {
        now += 1.0 / 60.0;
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
    assert!(renderer.is_at_bottom(), "the viewport was left scrolled back");
}

/// `⌘⇧R` on the settings screen removes the section's keys from the file rather than
/// writing the defaults into it (§7), and the row falls back to its default.
#[test]
fn resetting_a_section_removes_its_keys() {
    let Some(Harness {
        mut renderer,
        settings: path,
        ..
    }) = harness("reset") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.toggle_overlay(overlay::Kind::Palette, 0.0);
    type_query(&mut renderer, "use orchid");
    renderer.overlay_key(Key::Enter, Mods::default(), 0.0);
    assert!(std::fs::read_to_string(&path).unwrap().contains("orchid"));

    renderer.toggle_overlay(overlay::Kind::Settings, 0.0);
    // The swap runs the first panel's close curve out before the second opens.
    for _ in 0..64 {
        renderer.advance_overlay(1.0 / 120.0, 0.0);
    }
    let mods = Mods {
        command: true,
        shift: true,
        ..Mods::default()
    };
    let (outcome, _) = renderer.overlay_key(Key::Char('r'), mods, 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);

    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        !written.contains("theme"),
        "reset wrote the default in rather than removing the key: {written}"
    );
    assert_eq!(
        renderer.theme.key,
        mt_core::theme::DEFAULT_THEME_KEY,
        "the row did not fall back"
    );
}

/// `⌘F` — the whole find loop through the real renderer: open, type, walk, dismiss.
///
/// `MOTION_SETTINGS.md` §7 requires every panel shape to restore **the caret column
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
    assert_eq!(r.find_panel().query(), "the", "the panel dropped a character");

    // ⏎ walks; the panel is told where it landed so the counter can say `n/N`.
    let (outcome, _) = r.overlay_key(Key::Enter, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    assert_eq!(r.cursor_cell(), before, "walking a match moved the caret");

    // The three switches are reachable from the keyboard and each re-runs the search.
    let mut chord = Mods::default();
    chord.command = true;
    chord.shift = true;
    assert!(!r.find_panel().options().word);
    r.overlay_key(Key::Char('w'), chord, 0.0);
    assert!(r.find_panel().options().word, "⌘⇧W did not toggle `word`");

    // §7: `esc` closes and puts the caret back on the column it started on.
    let (outcome, _) = r.overlay_key(Key::Escape, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    // `close` starts the fade — the panel is drawn out rather than cut, so `kind` is
    // still `Find` until it lands. What matters here is that it gave the keyboard back.
    assert!(!r.overlay_has_focus(), "esc left the panel holding the keyboard");
    assert_eq!(r.cursor_cell(), before, "the find panel moved the caret");
    // The panel keeps its text — every find bar returns you to what you last looked
    // for — while the renderer drops its own copy so the matches stop being marked.
    assert_eq!(r.find_panel().query(), "the", "esc threw the query away");
}
