//! The font-size chords through a real `Renderer`: `⌘+`, `⌘-`, `⌘0`, and the broadcast
//! flag a chord leaves behind for the other windows.
//!
//! Its own test binary, and one process, because a chord is a settings write and there is
//! no Save button — it goes straight to disk. The settings file is real, and a test must
//! never write the developer's.
//!
//! These lived in the lib's own `mod tests` until a run of them rewrote
//! `~/.config/metalterm/settings.toml` down to the stepper's floor. That was not only the
//! developer's config: every other renderer in the same binary polls that file once a
//! second, so a neighbouring test measuring feed geometry would be regridded to a new font
//! size in the middle of its own measurement.

use std::rc::Rc;

use mt_gpu::{DRAWABLE_FORMAT, GpuContext, Renderer};

/// The config directory is process-global, so the tests that write one take turns.
static CONFIG: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held for the length of a test: while it lives, `XDG_CONFIG_HOME` is this test's.
struct Harness {
    renderer: Renderer,
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// Redirects the config directory and builds a sized renderer against it.
///
/// Returns `None` where there is no Metal device, like every other test in this crate.
fn harness(name: &str) -> Option<Harness> {
    let guard = CONFIG.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("mt-font-size-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;
    // SAFETY: the lock above makes this the only thread reading or writing the variable
    // for as long as the returned harness is alive.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
    // The store is loaded once and shared. Without this the second test in the binary
    // would be handed the first test's file, because the redirect above came too late.
    mt_gpu::settings_store::replace_for_tests(mt_core::settings::Settings::load());

    let ctx = GpuContext::new(DRAWABLE_FORMAT).ok()?;
    let mut renderer = Renderer::new(Rc::clone(&ctx), 2.0).ok()?;
    renderer.resize(1200.0, 700.0, 2.0);
    Some(Harness {
        renderer,
        _guard: guard,
    })
}

/// `⌘+`/`⌘=`: one press moves the font size by exactly the settings stepper's own
/// increment, so the keyboard and the Settings window row can never disagree about what
/// "one step" means.
#[test]
fn grow_font_size_steps_up_by_the_settings_increment() {
    let Some(Harness { mut renderer, .. }) = harness("grow") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.set_font_size(11.5);
    let (_, _, step) = mt_core::settings::range(mt_core::Field::FontSize);

    renderer.grow_font_size();

    assert!(
        (renderer.atlas().font().size() - (11.5 + step)).abs() < f64::EPSILON,
        "expected {} after one grow, got {}",
        11.5 + step,
        renderer.atlas().font().size()
    );
}

/// `⌘-` shrinks by the same increment, and stops exactly at the row's own floor — never
/// past it, the way `set_font_size`'s own clamp already promises the settings stepper.
#[test]
fn shrink_font_size_clamps_at_the_settings_floor() {
    let Some(Harness { mut renderer, .. }) = harness("shrink") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.set_font_size(11.5);
    let (min, _, _) = mt_core::settings::range(mt_core::Field::FontSize);

    for _ in 0..40 {
        renderer.shrink_font_size();
    }

    assert!(
        (renderer.atlas().font().size() - min).abs() < f64::EPSILON,
        "expected the floor {min}, got {}",
        renderer.atlas().font().size()
    );
}

/// `⌘0`: back to the shipped default, regardless of where `⌘+`/`⌘-` left it.
#[test]
fn reset_font_size_returns_to_the_shipped_default() {
    let Some(Harness { mut renderer, .. }) = harness("reset") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    renderer.grow_font_size();
    renderer.grow_font_size();
    let mt_core::Value::Float(default_size) = mt_core::Field::FontSize.default_value() else {
        panic!("FontSize's default is not a float");
    };

    renderer.reset_font_size();

    assert!(
        (renderer.atlas().font().size() - default_size).abs() < f64::EPSILON,
        "expected the default {default_size}, got {}",
        renderer.atlas().font().size()
    );
}

/// A font-size chord is a settings write like any other: the other windows must be told,
/// or a second terminal keeps the old size until something unrelated pokes it.
#[test]
fn a_font_size_chord_marks_the_change_for_other_windows() {
    let Some(Harness { mut renderer, .. }) = harness("broadcast") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    assert!(!renderer.took_setting_change(), "nothing changed yet");

    renderer.grow_font_size();

    assert!(
        renderer.took_setting_change(),
        "grow did not flag the change for the broadcast"
    );
    assert!(
        !renderer.took_setting_change(),
        "took_setting_change should have cleared the flag"
    );
}

/// The reason these four moved out of the lib's `mod tests`, pinned so they cannot move
/// back: a chord writes a real file, and that file must be this test's, never the
/// developer's.
#[test]
fn a_chord_writes_the_redirected_file_and_not_the_developers() {
    let Some(Harness { mut renderer, .. }) = harness("redirect") else {
        eprintln!("no Metal device; skipping");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "mt-font-size-{}-redirect",
        std::process::id()
    ));

    renderer.shrink_font_size();

    let written = std::fs::read_to_string(dir.join("metalterm/settings.toml"))
        .expect("the chord wrote no file under the redirected config directory");
    assert!(
        written.contains("font_size"),
        "the chord's write went somewhere other than the redirected file:\n{written}"
    );
}
