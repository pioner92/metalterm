#![cfg(test)]

//! Which history file a wrapped zsh uses.
//!
//! macOS `/etc/zshrc` sets `HISTFILE=${ZDOTDIR:-$HOME}/.zsh_history`, and it runs while
//! `ZDOTDIR` still points at our wrapper — so without a correction every session kept its
//! history in a temp directory, invisible to (and from) every other terminal.

use super::*;

fn zsh() -> Option<String> {
    let shell = std::env::var("SHELL").ok()?;
    (Path::new(&shell).file_name()? == "zsh").then_some(shell)
}

/// Whether this machine's `/etc/zshrc` assigns `HISTFILE` — the precondition of the bug.
fn system_zshrc_sets_histfile() -> bool {
    fs::read_to_string("/etc/zshrc").is_ok_and(|rc| rc.contains("HISTFILE="))
}

/// `name=<value>` for each expression, read back from a live wrapped session.
///
/// The terminator is expanded by the shell, so the echoed command line never matches it.
fn probe(pty: &Pty, exprs: &[(&str, &str)]) -> Vec<String> {
    let mut line = String::from("print -r --");
    for (name, expr) in exprs {
        line.push_str(&format!(" \"{name}=<{expr}>\""));
    }
    line.push_str(" \"MT_PROBE_${:-END}\"\n");
    pty.write(line.as_bytes()).unwrap();
    let out = read_until(pty, "MT_PROBE_END", Duration::from_secs(10));
    let end = out
        .rfind("MT_PROBE_END")
        .unwrap_or_else(|| panic!("the probe never answered:\n{out}"));
    let answer = &out[..end];
    exprs
        .iter()
        .map(|(name, _)| {
            let key = format!("{name}=<");
            let start = answer.rfind(&key).expect("probe field") + key.len();
            let len = answer[start..].find('>').expect("probe field end");
            answer[start..start + len].to_owned()
        })
        .collect()
}

/// How many of the session's history events are, verbatim, `entry`.
///
/// A count rather than a dump: the dump would contain earlier probe lines, and those
/// contain the probe's own delimiters.
fn history_count(pty: &Pty, entry: &str) -> usize {
    let expr = format!("${{#${{(@M)${{(@f)\"$(fc -ln 1)\"}}:#{entry}}}}}");
    probe(pty, &[("count", &expr)])[0].parse().expect("a count")
}

fn spawn_with_user_dir(home: &Path) -> Pty {
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.to_path_buf()));
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);
    pty
}

/// The same startup files under a plain zsh, with `home` as its `ZDOTDIR`.
fn plain_zsh(shell: &str, home: &Path, script: &str) -> String {
    let out = std::process::Command::new(shell)
        .args(["-i", "-c", script])
        .env_clear()
        .env("HOME", std::env::var_os("HOME").unwrap())
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .env("ZDOTDIR", home)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("plain zsh");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The differential: the wrapped session ends up with exactly the `HISTFILE` a plain zsh
/// reading the same files would — both at the prompt and while the user's `.zshrc` runs,
/// which is when a plugin or `fc -R` would read it. Twice: with the startup files in
/// `ZDOTDIR` itself, and with a `.zshenv` that relocates `ZDOTDIR`, which moves the
/// directory `/etc/zshrc` derives the file from.
#[test]
fn the_history_file_is_the_one_a_plain_zsh_would_use() {
    let Some(shell) = zsh() else { return };
    for relocate in [false, true] {
        let home = scratch_dir("zsh-histfile-plain");
        let rc_dir = if relocate { home.join("moved") } else { home.clone() };
        fs::create_dir_all(&rc_dir).unwrap();
        if relocate {
            fs::write(home.join(".zshenv"), format!("ZDOTDIR={}\n", rc_dir.display())).unwrap();
        }
        let capture = "typeset -g MT_HF_IN_RC=${HISTFILE-unset}\n";
        fs::write(rc_dir.join(".zshrc"), capture).unwrap();

        let script = "print -r -- \"$MT_HF_IN_RC|${HISTFILE-unset}\"";
        let native = plain_zsh(&shell, &home, script);
        let native = native.trim_end();
        if system_zshrc_sets_histfile() {
            // Otherwise both sides are `unset` and the comparison below proves nothing.
            assert_eq!(
                native,
                format!("{0}|{0}", rc_dir.join(".zsh_history").display()),
                "the plain-zsh baseline is not the one `/etc/zshrc` promises"
            );
        }

        let pty = spawn_with_user_dir(&home);
        let got = probe(
            &pty,
            &[
                ("rc", "$MT_HF_IN_RC"),
                ("now", "${HISTFILE-unset}"),
                ("wrapper", "$METALTERM_ZDOTDIR"),
            ],
        );
        assert_eq!(
            format!("{}|{}", got[0], got[1]),
            native,
            "the wrapped zsh chose a different history file than a plain one (relocate: {relocate})"
        );
        assert!(
            !got[1].starts_with(&got[2]),
            "history is still kept inside the wrapper directory: {}",
            got[1]
        );
        let _ = fs::remove_dir_all(&home);
    }
}

/// A `HISTFILE` the user's own files set — absolute or relative to `ZDOTDIR` — is theirs;
/// only the value `/etc/zshrc` derived from the wrapper is moved. (An *unset* one is not
/// native: `_metalterm_setup_history` deliberately supplies a default.)
#[test]
fn a_history_file_the_user_chose_is_left_alone() {
    let Some(shell) = zsh() else { return };
    let custom = scratch_dir("zsh-histfile-custom-target").join("my_history");
    let cases = [
        (
            format!("HISTFILE={}\n", custom.display()),
            custom.display().to_string(),
        ),
        ("HISTFILE=${ZDOTDIR:-$HOME}/.hist_via_zdotdir\n".into(), String::new()),
    ];
    for (rc, expected) in cases {
        let home = scratch_dir("zsh-histfile-custom");
        fs::write(home.join(".zshrc"), &rc).unwrap();
        let expected = if expected.is_empty() {
            home.join(".hist_via_zdotdir").display().to_string()
        } else {
            expected
        };
        assert_eq!(
            plain_zsh(&shell, &home, "print -r -- ${HISTFILE-unset}").trim_end(),
            expected,
            "baseline for {rc:?}"
        );
        let pty = spawn_with_user_dir(&home);
        let got = probe(&pty, &[("now", "${HISTFILE-unset}")]);
        assert_eq!(got[0], expected, "the wrapper overrode the user's {rc:?}");
        let _ = fs::remove_dir_all(&home);
    }
    let _ = fs::remove_dir_all(custom.parent().unwrap());
}

/// The reported bug, end to end: commands another terminal wrote to the history file are
/// recallable here, a command run here lands in that file, and with `share_history` a
/// line appended by another terminal mid-session is picked up at the next prompt.
#[test]
fn history_is_shared_with_other_terminals_through_the_users_file() {
    if zsh().is_none() || !system_zshrc_sets_histfile() {
        return;
    }
    let home = scratch_dir("zsh-histfile-shared");
    let file = home.join(".zsh_history");
    fs::write(&file, "echo mt_seed_from_other_terminal\n").unwrap();
    fs::write(
        home.join(".zshrc"),
        "HISTSIZE=100\nSAVEHIST=100\nunsetopt extended_history\nsetopt share_history\n",
    )
    .unwrap();

    let pty = spawn_with_user_dir(&home);
    assert!(
        history_count(&pty, "echo mt_seed_from_other_terminal") > 0,
        "history written by another terminal was not loaded"
    );

    pty.write(b"echo mt_typed_${:-here}\n").unwrap();
    // Read, not slept past: the shell waits on terminal queries only this answers.
    read_until(&pty, "mt_typed_here", Duration::from_secs(10));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saved = String::new();
    while Instant::now() < deadline {
        saved = fs::read_to_string(&file).unwrap_or_default();
        if saved.contains("mt_typed_") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        saved.contains("echo mt_typed_${:-here}"),
        "a command run here never reached the user's history file:\n{saved}"
    );

    let mut other = fs::OpenOptions::new().append(true).open(&file).unwrap();
    io::Write::write_all(&mut other, b"echo mt_live_from_other_terminal\n").unwrap();
    drop(other);
    pty.write(b":\n").unwrap();
    assert!(
        history_count(&pty, "echo mt_live_from_other_terminal") > 0,
        "a line another terminal appended mid-session never arrived"
    );
    let _ = fs::remove_dir_all(&home);
}

/// zsh loads `HISTFILE` itself once startup ends. The dock's suggestion seed reads the
/// same file earlier, during `.zshrc`; into the live list it made every event appear twice,
/// so Up walked the whole history a second time. The seed must still be taken, the file
/// must not be rewritten by it, and each event must be listed once.
#[test]
fn seeding_suggestions_neither_duplicates_history_nor_rewrites_the_file() {
    if zsh().is_none() || !system_zshrc_sets_histfile() {
        return;
    }
    let home = scratch_dir("zsh-histfile-once");
    let file = home.join(".zsh_history");
    let seed = "echo mt_seed_one\necho mt_seed_two\n";
    fs::write(&file, seed).unwrap();
    fs::write(home.join(".zshrc"), "").unwrap();

    let pty = spawn_with_user_dir(&home);
    let got = probe(
        &pty,
        &[
            ("dock", "$_metalterm_input_dock_mode"),
            ("seeded", "${_metalterm_history_recent[(Ie)echo mt_seed_two]}"),
        ],
    );
    assert_eq!(got[0], "1", "the precondition — dock mode, which seeds — does not hold");
    assert_ne!(got[1], "0", "the suggestion seed lost the file's history");
    for entry in ["echo mt_seed_one", "echo mt_seed_two"] {
        assert_eq!(history_count(&pty, entry), 1, "`{entry}` is not listed exactly once");
    }
    let on_disk = fs::read_to_string(&file).unwrap();
    assert!(
        on_disk.starts_with(seed) && on_disk.matches("mt_seed_one").count() == 1,
        "startup rewrote the history file:\n{on_disk}"
    );
    let _ = fs::remove_dir_all(&home);
}

/// A process that did not ask for the user's config (tests, `ShellSettings::Defaults`)
/// keeps no history at all: not the developer's real `~/.zsh_history`, and not a shared
/// file whose old commands would resurface as a later run's suggestions.
#[test]
fn a_bare_session_keeps_no_history() {
    if zsh().is_none() || shell_settings() != ShellSettings::Defaults {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    let got = probe(&pty, &[("now", "${HISTFILE-unset}")]);
    assert_eq!(got[0], "/dev/null", "a bare session keeps a history file");
}
