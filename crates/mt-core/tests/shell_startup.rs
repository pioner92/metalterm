//! `shell.startup_command` reaches the shell, and runs before its first prompt mark.
//!
//! Its own test binary and one `#[test]`, for the reason `shell_command.rs` gives:
//! `XDG_CONFIG_HOME` decides which settings file the spawn reads, and it is process-wide.
//!
//! A **real** zsh, because the mechanism *is* the shell integration — the value travels in
//! `METALTERM_STARTUP` and the generated `.zshrc` evaluates it. A probe script would prove
//! nothing: it has no integration, and this test's whole subject is the integration.
//!
//! Two things are measured, and the second is the one the row had to decide:
//!
//! 1. The command runs at all — its marker appears on the pty.
//! 2. It runs **before** the first `OSC 133;A`. The integration emits that from `precmd`,
//!    which cannot fire until the rc file has returned, so a marker after it would mean the
//!    command had been typed at the prompt instead of evaluated by the shell — the
//!    `MT_INPUT` failure this mechanism was chosen to avoid.

use std::path::Path;
use std::time::{Duration, Instant};

use mt_core::{Pty, ShellSettings, WinSize, default_theme, set_shell_settings};

const SIZE: WinSize = WinSize {
    rows: 24,
    cols: 80,
    width_px: 800,
    height_px: 480,
};

fn write_settings(config: &Path, body: &str) {
    let dir = config.join("metalterm");
    std::fs::create_dir_all(&dir).expect("could not create the config directory");
    std::fs::write(dir.join("settings.toml"), body).expect("could not write settings.toml");
}

/// Reads until `needle` shows up, or the deadline passes. Returns everything read.
fn read_until(pty: &Pty, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if Pty::wait_readable(pty.raw_fd(), 100).unwrap_or(false) {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        if String::from_utf8_lossy(&out).contains(needle) {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn a_startup_command_runs_in_the_shell_before_its_first_prompt_mark() {
    if !Path::new("/bin/zsh").exists() {
        // "shell" is what puts this on `xtask/src/gate.rs`'s `shell` capability rather
        // than `unclassified`, which is where a message without it lands.
        eprintln!("no /bin/zsh shell; skipping");
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "mt-shell-startup-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config = root.join("config");
    std::fs::create_dir_all(&config).expect("could not create the temp root");
    // SAFETY: single-threaded — this binary holds exactly one test, for this reason.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &config) };
    // The settings file is this test's subject, so it asks for it: since `R9e-07` the spawn
    // path reads no config unless a process says it wants the user's. `shell_command.rs`'s
    // phase 4 is the guard on the other side of that switch.
    set_shell_settings(ShellSettings::UserConfig);

    // The control first: the same shell, the same everything, with no startup command.
    // Without it, a marker that came from somewhere else would read as a pass.
    write_settings(&config, "[shell]\ncommand = \"/bin/zsh\"\n");
    let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the control");
    let control = read_until(&pty, "mt-probe-startup", Duration::from_secs(8));
    drop(pty);
    assert!(
        !control.contains("mt-probe-startup"),
        "the marker appeared with no startup command set; the pty said {control:?}"
    );
    assert!(
        control.contains("\u{1b}]133;A"),
        "the control never reached a prompt mark, so the ordering below means nothing; \
         the pty said {control:?}"
    );

    write_settings(
        &config,
        "[shell]\ncommand = \"/bin/zsh\"\nstartup_command = \"echo mt-probe-startup\"\n",
    );
    let pty = Pty::spawn_in(SIZE, default_theme(), None).expect("could not spawn the shell");
    // Read to the **prompt mark**, not to the marker: stopping at the marker would end the
    // read before the thing it is being compared against had arrived.
    let said = read_until(&pty, "\u{1b}]133;A", Duration::from_secs(15));
    drop(pty);
    let marker = said
        .find("mt-probe-startup")
        .unwrap_or_else(|| panic!("the startup command never ran; the pty said {said:?}"));
    let prompt_mark = said
        .find("\u{1b}]133;A")
        .unwrap_or_else(|| panic!("the shell never emitted a prompt mark; the pty said {said:?}"));
    assert!(
        marker < prompt_mark,
        "the startup command ran at or after the first prompt mark, which is what typing \
         into the pty would look like; the pty said {said:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
