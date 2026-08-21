//! `shell.command` reaches the program a session actually execs.
//!
//! Its own test binary, and **one** `#[test]`, because both halves of what it measures are
//! process-wide: `XDG_CONFIG_HOME` decides which settings file `Pty::spawn_in` reads, and
//! `$SHELL` is the fallback it is being compared against. A second test running beside this
//! one in the same process would be reading the other's environment.
//!
//! The measurement is deliberately **not** a settings round trip — that is proved in
//! `settings.rs`'s own tests, and a field that round-trips through a file while changing
//! nothing is exactly the failure W8 is named after. The needle here is a marker only the
//! spawned program can print, read back off the pty master.
//!
//! Three phases, in order, and the middle one is the control: a *different* value in the
//! file has to produce a *different* program, or the first phase cannot be distinguished
//! from a test that measured `$SHELL` all along.
//!
//! **A fourth phase since `R9e-07`, and it is this file's own inverse.** Reading the config
//! at all is now something a process asks for ([`ShellSettings`]); the default reads no file.
//! Phase 4 puts the default back with the same file still on disk and the same probe still
//! named in it, and requires the spawn to ignore it. Phases 1–3 measure that the file
//! *reaches* the shell; phase 4 measures that nothing reads it unasked — which is what makes
//! every other suite in this workspace independent of the machine's config.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mt_core::{
    Pty, ShellSettings, WinSize, default_theme, set_shell_settings, shell_settings_declared,
};

const SIZE: WinSize = WinSize {
    rows: 24,
    cols: 80,
    width_px: 800,
    height_px: 480,
};

/// A shell that says one word and then stays alive.
///
/// It has to stay alive: reading a pty master after its last slave closes is an `EIO` on
/// macOS, so a program that printed and exited would be a race against the drain rather
/// than a measurement.
fn write_probe_shell(dir: &Path, name: &str, marker: &str) -> PathBuf {
    let path = dir.join(name);
    let mut file = std::fs::File::create(&path).expect("could not write the probe shell");
    write!(file, "#!/bin/sh\necho {marker}\nsleep 30\n").expect("could not write the probe shell");
    drop(file);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("could not make the probe shell executable");
    path
}

fn write_settings(config: &Path, body: &str) {
    let dir = config.join("metalterm");
    std::fs::create_dir_all(&dir).expect("could not create the config directory");
    std::fs::write(dir.join("settings.toml"), body).expect("could not write settings.toml");
}

/// Everything the child printed within `timeout`, or as much of it as arrived.
fn drain(pty: &Pty, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        // `spawn_shell` sets the master non-blocking, so the wait is what paces this.
        if Pty::wait_readable(pty.raw_fd(), 100).unwrap_or(false) {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        if String::from_utf8_lossy(&out).contains("mt-probe-") {
            // One more short read, so a marker split across two reads is whole.
            if Pty::wait_readable(pty.raw_fd(), 50).unwrap_or(false)
                && let Ok(n) = pty.read(&mut buf)
            {
                out.extend_from_slice(&buf[..n]);
            }
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn the_configured_shell_is_the_program_a_session_execs() {
    let root = std::env::temp_dir().join(format!(
        "mt-shell-command-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config = root.join("config");
    std::fs::create_dir_all(&config).expect("could not create the temp root");
    let alpha = write_probe_shell(&root, "alpha-shell", "mt-probe-alpha");
    let bravo = write_probe_shell(&root, "bravo-shell", "mt-probe-bravo");

    // 0. `R3e-04`. Before anything installs a source, the process is in the state a second
    //    entry point would spawn from — and it is *distinguishable* from a deliberate
    //    `Defaults` rather than identical to it. This binary is the only place in the tree
    //    that can assert it: it holds one test, so nothing has run before this line.
    assert!(
        !shell_settings_declared(),
        "a process that has installed nothing must report the undeclared state — without \
         that distinction a spawn from a second entry point is indistinguishable from one \
         that chose the defaults, which is `R3e-04`"
    );

    // SAFETY: single-threaded — this binary holds exactly one test, for this reason.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &config) };
    // The file is this test's subject, so this is one of the two binaries that asks for it.
    set_shell_settings(ShellSettings::UserConfig);
    // The other half of the control: the reader has to be able to say **both**, or a
    // predicate stuck at `false` would pass the assertion above witnessing nothing
    // (METHOD §6).
    assert!(
        shell_settings_declared(),
        "installing a source did not make the process report one"
    );

    // 1. The file names alpha, so alpha is what runs.
    write_settings(
        &config,
        &format!("[shell]\ncommand = \"{}\"\n", alpha.display()),
    );
    let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the alpha shell");
    let said = drain(&pty, Duration::from_secs(10));
    drop(pty);
    assert!(
        said.contains("mt-probe-alpha"),
        "the configured shell never ran; the pty said {said:?}"
    );
    assert!(
        !said.contains("mt-probe-bravo"),
        "the wrong probe answered; the pty said {said:?}"
    );

    // 2. The control. A different value must produce a different program — without this,
    //    phase 1 cannot be told apart from a spawn that read `$SHELL` and ignored the file.
    write_settings(
        &config,
        &format!("[shell]\ncommand = \"{}\"\n", bravo.display()),
    );
    let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the bravo shell");
    let said = drain(&pty, Duration::from_secs(10));
    drop(pty);
    assert!(
        said.contains("mt-probe-bravo"),
        "changing the setting did not change the program; the pty said {said:?}"
    );
    assert!(
        !said.contains("mt-probe-alpha"),
        "the previous shell answered the second spawn; the pty said {said:?}"
    );

    // 3. No value in the file falls back to `$SHELL`, which is what the build did before
    //    there was a row for this — so a config that never names one, and a config just
    //    reset with `⌘⇧R`, behave the same.
    write_settings(&config, "[shell]\nscrollback = 10000\n");
    // SAFETY: still single-threaded.
    unsafe { std::env::set_var("SHELL", &alpha) };
    let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the fallback");
    let said = drain(&pty, Duration::from_secs(10));
    drop(pty);
    assert!(
        said.contains("mt-probe-alpha"),
        "an unset `shell.command` did not fall back to $SHELL; the pty said {said:?}"
    );

    // 4. `R9e-07`. The same file, naming bravo again, and the default source back in place:
    //    the spawn must read nothing and exec `$SHELL` — alpha, from phase 3. Without this
    //    the fix is a switch nobody proves is off, and every test in this workspace that
    //    spawns a shell goes on depending on the config of the machine it runs on.
    //
    //    `$SHELL` is alpha and the file names bravo, so the two answers are distinguishable
    //    in *both* directions: a spawn that read the file says bravo, one that did not says
    //    alpha. That is why phase 3 sets `$SHELL` to a probe rather than leaving it alone.
    write_settings(
        &config,
        &format!("[shell]\ncommand = \"{}\"\n", bravo.display()),
    );
    let was = set_shell_settings(ShellSettings::Defaults);
    assert_eq!(
        was,
        ShellSettings::UserConfig,
        "phase 1 never installed the file source"
    );
    // `Defaults` is a **declaration**, not an absence: a process that says it wants the
    // defaults has met `R3e-04`'s invariant and must not be reported as one that never chose.
    assert!(
        shell_settings_declared(),
        "asking for the defaults reported as never having asked"
    );
    let pty =
        Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the unasked shell");
    let said = drain(&pty, Duration::from_secs(10));
    drop(pty);
    assert!(
        !said.contains("mt-probe-bravo"),
        "the spawn read `settings.toml` without being asked to — `R9e-07` is back; the pty said {said:?}"
    );
    assert!(
        said.contains("mt-probe-alpha"),
        "the unasked spawn did not fall through to $SHELL; the pty said {said:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
