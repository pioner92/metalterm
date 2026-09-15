//! What a spawned child does *not* inherit.
//!
//! `pty::inherited_lie` decides it, and its own unit test pins the predicate. This is the
//! other half — that the predicate is actually wired into the environment the child is
//! handed — and it cannot be a unit test: the only way to plant an inherited variable is
//! to put it in this process's environment, which is process-wide.
//!
//! Its own test binary, and **one** `#[test]`, for the reason `shell_command.rs` gives:
//! `$SHELL` and the planted variables are process-wide, so a second test running beside
//! this one would be reading this one's environment.
//!
//! **Both directions, because a scrub that took too much would pass a one-sided test.**
//! `LC_TERMINAL` goes and `LC_CTYPE` stays, and those two differ by five characters — a
//! predicate that matched `LC_` would silently take the user's locale with it, and over
//! `ssh` it is exactly the locale variables that travel.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mt_core::{Pty, ShellSettings, WinSize, default_theme, set_shell_settings};

const SIZE: WinSize = WinSize {
    rows: 24,
    cols: 80,
    width_px: 800,
    height_px: 480,
};

/// Variables a session started from another terminal inherits, and must not pass on. One
/// per family that `inherited_lie` names.
const PLANTED: [(&str, &str); 9] = [
    ("COLUMNS", "999"),
    ("LINES", "999"),
    ("TERMCAP", "mt-should-not-survive"),
    ("LC_TERMINAL", "iTerm2"),
    ("TERM_SESSION_ID", "w0t0p0:mt-should-not-survive"),
    ("GHOSTTY_RESOURCES_DIR", "/mt-should-not-survive"),
    ("KITTY_WINDOW_ID", "7"),
    ("TMUX", "/private/tmp/tmux-501/default,1,0"),
    ("TMUX_PANE", "%0"),
];

/// The control: ordinary variables, one of them a hair away from a scrubbed name.
const KEPT: [(&str, &str); 2] = [("LC_CTYPE", "mt-control"), ("EDITOR", "mt-control")];
const TAB_URL: &str = "metalterm://tab/0123456789abcdef";

/// A shell that reports its environment and then stays alive — reading a pty master after
/// the last slave closes is an `EIO` on macOS, so a program that printed and exited would
/// be a race against the drain rather than a measurement.
///
/// `/bin/sh` non-interactive sets neither `COLUMNS` nor `LINES` of its own, so what it
/// prints for those is what it was handed and nothing else.
fn write_probe_shell(dir: &Path) -> PathBuf {
    let path = dir.join("env-probe-shell");
    let mut file = std::fs::File::create(&path).expect("could not write the probe shell");
    let mut script = String::from("#!/bin/sh\nprintf 'mt-probe-env'\n");
    for (key, _) in PLANTED.iter().chain(KEPT.iter()) {
        script.push_str(&format!("printf ' {key}=[%s]' \"${key}\"\n"));
    }
    script.push_str("printf ' METALTERM_TAB_URL=[%s]' \"${METALTERM_TAB_URL}\"\n");
    script.push_str("printf ' PWD=[%s]' \"$(pwd -P)\"\n");
    script.push_str("printf ' TERM=[%s]\\n' \"$TERM\"\nsleep 30\n");
    file.write_all(script.as_bytes())
        .expect("could not write the probe shell");
    drop(file);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("could not make the probe shell executable");
    path
}

fn drain(pty: &Pty, timeout: Duration) -> String {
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
        if String::from_utf8_lossy(&out).contains("TERM=[") {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn another_terminals_leftovers_do_not_reach_the_child() {
    let root = std::env::temp_dir().join(format!(
        "mt-child-env-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("could not create the temp root");
    let probe = write_probe_shell(&root);
    let exact_cwd = root.join("exact-cwd");
    std::fs::create_dir(&exact_cwd).expect("could not create the exact child cwd");
    let exact_cwd = std::fs::canonicalize(exact_cwd).expect("could not canonicalize child cwd");

    // SAFETY: single-threaded — this binary holds exactly one test, for this reason.
    unsafe {
        for (key, value) in PLANTED.iter().chain(KEPT.iter()) {
            std::env::set_var(key, value);
        }
        std::env::set_var("SHELL", &probe);
        std::env::set_var("METALTERM_TAB_URL", "metalterm://tab/inherited-wrong-value");
    }
    // §8's defaults, declared: this test is about the environment, and reading the
    // machine's `settings.toml` would make it depend on the developer's own config.
    set_shell_settings(ShellSettings::Defaults);

    let pty = Pty::spawn_in_with_tab_url(SIZE, default_theme(), Some(&exact_cwd), Some(TAB_URL))
        .expect("could not spawn the probe shell");
    let said = drain(&pty, Duration::from_secs(10));
    drop(pty);
    let _ = std::fs::remove_dir_all(&root);

    assert!(
        said.contains("mt-probe-env"),
        "the probe never ran; the pty said {said:?}"
    );
    for (key, value) in PLANTED {
        assert!(
            said.contains(&format!("{key}=[]")),
            "{key} reached the child — it was planted as {value:?} and the pty said {said:?}"
        );
    }
    for (key, value) in KEPT {
        assert!(
            said.contains(&format!("{key}=[{value}]")),
            "{key} was scrubbed and should not have been; the pty said {said:?}"
        );
    }
    assert!(
        said.contains(&format!("METALTERM_TAB_URL=[{TAB_URL}]")),
        "the explicit owning tab URL did not replace the inherited value; the pty said {said:?}"
    );
    assert!(
        said.contains(&format!("PWD=[{}]", exact_cwd.display())),
        "the exact requested cwd did not reach the child together with its tab URL; the pty said {said:?}"
    );
    // The spawn is doing its own half of the job while it is at it: something has to be
    // set, or a child with an empty environment would pass every assertion above.
    assert!(
        said.contains("TERM=[xterm-metalterm]") || said.contains("TERM=[xterm-256color]"),
        "the child was handed no usable TERM; the pty said {said:?}"
    );
}
