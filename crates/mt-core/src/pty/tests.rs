#![cfg(test)]

use super::*;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

/// `R9h-04`: **the fold's guard, and it is not a comparison of two lists.**
///
/// Comparing `settings::INTEGRATED_SHELLS` against `Integration::ALL` would only prove
/// that a copy still matches its copy. What can actually rot is the *other* seam: the
/// row promises a startup command, and the spawn must supply an rc hook or native
/// argument. Every variant needs both a leaf name and a concrete execution route.
#[test]
fn every_shell_the_row_promises_has_a_startup_execution_route() {
    for kind in Integration::ALL {
        assert!(
            crate::settings::shell_runs_startup_command(kind.leaf()),
            "`{}` has an integration and the row promises nothing for it",
            kind.leaf()
        );
        // A full path, the way `shell.command` actually holds one.
        assert!(
            crate::settings::shell_runs_startup_command(&format!("/bin/{}", kind.leaf())),
            "`/bin/{}` did not resolve to its leaf",
            kind.leaf()
        );
        let generated = match kind {
            Integration::Nushell => {
                let config = SpawnConfig {
                    shell: "/opt/homebrew/bin/nu".into(),
                    startup_command: Some("$env.MT_TEST = 'literal'".into()),
                    input_dock: true,
                };
                let exec = ShellExec::for_shell(&config, default_theme(), None).unwrap();
                assert_eq!(
                    exec.initial_command.as_deref(),
                    Some(c"$env.MT_TEST = 'literal'")
                );
                assert!(exec.rcfile.is_none());
                assert!(!exec.expects_edit_line);
                assert!(
                    !exec
                        .env
                        .iter()
                        .any(|e| e.as_bytes().starts_with(b"METALTERM_STARTUP="))
                );
                continue;
            }
            Integration::Zsh => zsh_interactive_wrapper(false),
            Integration::Bash => {
                let env_file = prepare_bash_integration().expect("bash integration");
                fs::read_to_string(env_file).expect("the bash env file")
            }
            Integration::Fish => {
                let dir = prepare_fish_integration().expect("fish integration");
                let snippet = dir
                    .join("fish")
                    .join("vendor_conf.d")
                    .join("metalterm_startup.fish");
                fs::read_to_string(snippet).expect("the fish startup snippet")
            }
        };
        assert!(
            generated.contains("METALTERM_STARTUP"),
            "the rc file this build writes for `{}` never reads the variable:\n{generated}",
            kind.leaf()
        );
    }

    // And the row promises nothing it cannot keep. `sh` is the one worth naming: it is
    // what an empty `$SHELL` falls back to at the fork, and it gets no rc file.
    for bare in ["/bin/tcsh", "/bin/ksh", "/bin/sh", "", "   "] {
        assert!(
            !crate::settings::shell_runs_startup_command(bare),
            "the row promised `{bare}` would run the startup command"
        );
    }

    // One list, still: this is the weak half of the test and it is here only to catch
    // a re-introduced copy, not to stand on its own.
    assert_eq!(
        crate::settings::INTEGRATED_SHELLS.len(),
        Integration::ALL.len()
    );
    for (promised, kind) in crate::settings::INTEGRATED_SHELLS
        .iter()
        .zip(Integration::ALL)
    {
        assert_eq!(*promised, kind.leaf());
    }
}

#[test]
fn nushell_startup_argv_is_optional_literal_and_rejects_nul_before_fork() {
    let mut config = SpawnConfig {
        shell: "/opt/homebrew/bin/nu".into(),
        startup_command: None,
        input_dock: false,
    };
    let exec = ShellExec::for_shell(&config, default_theme(), None).unwrap();
    assert!(exec.initial_command.is_none());
    assert_eq!(exec.argv0.as_c_str(), c"-nu");
    let command = "$env.TEST = 'a b';\nprint \"$literal (text)\"";
    config.startup_command = Some(command.into());
    let exec = ShellExec::for_shell(&config, default_theme(), None).unwrap();
    assert_eq!(exec.initial_command.unwrap().as_bytes(), command.as_bytes());
    config.startup_command = Some("print before\0print after".into());
    assert!(
        matches!(ShellExec::for_shell(&config, default_theme(), None),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
}

/// The default dock mode loads the user's configuration and takes only its prompt away.
/// The wrapper carries both modes, so the replacement must stay behind the per-session
/// guard rather than becoming unconditional cache state.
#[test]
fn the_zsh_wrapper_loads_the_users_config_but_not_their_prompt() {
    let rc = zsh_interactive_wrapper(false);
    assert!(
        rc.contains("METALTERM_USER_ZDOTDIR"),
        "the wrapper no longer sources the user's startup files:\n{rc}"
    );
    // §6's two characters and nothing else — a committed row keeps its `❯`, and a
    // right-hand prompt would share the input's row.
    assert!(rc.contains("PROMPT='\u{276f} '"), "wrong prompt:\n{rc}");
    assert!(rc.contains("RPROMPT=''"));
    assert!(rc.contains("metalterm-integration.zsh"));
    assert!(
        rc.contains("if (( _metalterm_input_dock_mode )); then"),
        "the cached wrapper does not choose dock mode per session:\n{rc}"
    );

    // The user's own file first: the integration has to install its hooks *after*
    // anything of theirs that assigns `precmd_functions` wholesale, or OSC 133 and the
    // buffer reports go with it. `~/.metaltermrc` then overrides their file, and the
    // prompt is set after everything so no theme can put its own back.
    let users_rc = rc.find("source \"$METALTERM_PHASE_DIR/.zshrc\"").unwrap();
    let integration = rc.find("metalterm-integration.zsh").unwrap();
    let metaltermrc = rc.find("metaltermrc").unwrap();
    let line_editor = rc.find("_metalterm_setup_line_editor").unwrap();
    let prompt = rc.find("PROMPT='").unwrap();
    let mode = rc.find("typeset -gr _metalterm_input_dock_mode").unwrap();
    assert!(
        mode < users_rc
            && users_rc < integration
            && integration < metaltermrc
            && metaltermrc < line_editor
            && line_editor < prompt,
        "the mode was not frozen before user code or startup order changed:\n{rc}"
    );
    assert!(
        rc.find("_metalterm_apply_shell_colors").unwrap() < prompt,
        "shell colours must be ready before the prompt: \n{rc}"
    );
    // `TERM` names the terminfo entry the emulator's capabilities are declared in, so
    // a startup file that overwrites it has to be undone before anything is launched.
    assert!(
        rc.find("TERM=$METALTERM_SAVED_TERM").unwrap() > users_rc,
        "TERM is not restored after the user's file:\n{rc}"
    );
    // What the per-prompt re-assertion restores is captured after the startup command
    // has run, so overriding the prompt still works.
    let captured = rc.find("_metalterm_prompt=$PROMPT").unwrap();
    assert!(
        captured > rc.find("METALTERM_STARTUP").unwrap(),
        "the prompt is captured before the startup command can override it:\n{rc}"
    );
}

#[test]
fn ordinary_zsh_wrappers_pay_no_runtime_cost_for_profiler_markers() {
    let ordinary = zsh_interactive_wrapper(false);
    let traced = zsh_interactive_wrapper(true);

    assert!(!ordinary.contains("METALTERM_STARTUP_EPOCH"));
    assert!(traced.contains("METALTERM_STARTUP_EPOCH"));
    assert!(!zsh_phase_wrapper(".zshenv", false).contains("METALTERM_STARTUP_EPOCH"));
    assert!(zsh_phase_wrapper(".zshenv", true).contains("METALTERM_STARTUP_EPOCH"));
}

#[test]
fn input_surface_plan_separates_shell_capability_from_layout_preference() {
    let cases = [
        // integration, requested, custom dock, bottom anchor
        (Some(Integration::Zsh), false, false, false),
        (Some(Integration::Zsh), true, true, true),
        (Some(Integration::Bash), false, false, false),
        (Some(Integration::Bash), true, false, true),
        (Some(Integration::Fish), false, false, false),
        (Some(Integration::Fish), true, false, true),
        (Some(Integration::Nushell), false, false, false),
        (Some(Integration::Nushell), true, false, true),
        (None, false, false, false),
        (None, true, false, true),
    ];

    for (integration, requested, custom_dock, bottom_anchor) in cases {
        assert_eq!(
            ShellInputPlan::new(integration, requested),
            ShellInputPlan {
                custom_dock,
                feed_bottom_anchor: bottom_anchor,
            },
            "integration={integration:?}, input_dock={requested}"
        );
    }
}

#[test]
fn input_dock_prediction_uses_the_same_shell_leaf_as_spawn() {
    assert_eq!(
        integration_for_shell(OsStr::new("/bin/zsh")),
        Some(Integration::Zsh)
    );
    assert_eq!(
        integration_for_shell(OsStr::new("/opt/homebrew/bin/bash")),
        Some(Integration::Bash)
    );
    assert_eq!(
        integration_for_shell(OsStr::new("/opt/homebrew/bin/fish")),
        Some(Integration::Fish)
    );
    assert_eq!(
        integration_for_shell(OsStr::new("/tmp/metalterm-zsh-launcher")),
        None
    );
    assert!(input_dock_expected("zsh", true));
    assert!(input_dock_expected(" /opt/homebrew/bin/zsh ", true));
    assert!(!input_dock_expected("/bin/zsh", false));
    assert!(!input_dock_expected("/bin/bash", true));
    assert!(!input_dock_expected("/tmp/zsh-wrapper", true));
    assert!(input_dock_expected_for_shell(
        OsStr::from_bytes(b"/tmp/\xff/zsh"),
        true
    ));
}

#[test]
fn zsh_wrapper_cache_key_tracks_every_generated_file() {
    let original = [
        ("metalterm-integration.zsh", b"integration".as_slice()),
        (".zshrc", b"wrapper".as_slice()),
    ];
    let changed_body = [
        ("metalterm-integration.zsh", b"integration".as_slice()),
        (".zshrc", b"new wrapper".as_slice()),
    ];
    let changed_phase = [
        ("metalterm-integration.zsh", b"integration".as_slice()),
        (".zprofile", b"wrapper".as_slice()),
    ];
    assert_ne!(zsh_wrapper_hash(&original), zsh_wrapper_hash(&changed_body));
    assert_ne!(
        zsh_wrapper_hash(&original),
        zsh_wrapper_hash(&changed_phase)
    );
}

#[test]
fn integration_file_cache_reuses_exact_bytes_and_repairs_corruption() {
    let path = std::env::temp_dir().join(format!(
        "metalterm-zsh-cache-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    write_cached_integration_file(&path, b"expected").unwrap();
    let inode = fs::metadata(&path).unwrap().ino();

    write_cached_integration_file(&path, b"expected").unwrap();
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    write_cached_integration_file(&path, b"expected").unwrap();
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    fs::write(&path, b"truncated").unwrap();
    write_cached_integration_file(&path, b"expected").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"expected");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let _ = fs::remove_file(path);
}

thread_local! {
    /// Points the spawn at a *controlled* user config for one test.
    ///
    /// Thread-local on purpose. Tests run in parallel threads in one process, so a
    /// global — an environment variable especially — would let this test's fake
    /// config leak into whichever zsh test happened to be spawning beside it. It is
    /// read on the spawning thread, before `forkpty`.
    static TEST_USER_ZDOTDIR: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn test_user_zdotdir() -> Option<PathBuf> {
    TEST_USER_ZDOTDIR.with(|dir| dir.borrow().clone())
}

/// A user precmd may write before zsh draws the prompt. Pure does exactly this: its
/// preprompt renderer calls a bare `print`, leaving the prompt one row below the point
/// where the first integration hook runs. OSC 133 `A` must therefore come from the
/// final hook, or the renderer colours that empty row instead of the visible chevron.
#[test]
fn a_newline_from_a_user_precmd_does_not_separate_the_prompt_mark_from_its_chevron() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let home = scratch_dir("zsh-newline-before-prompt");
    fs::write(
        home.join(".zshrc"),
        "_newlining_precmd() { print; }\n\
         precmd_functions=(_newlining_precmd)\n",
    )
    .unwrap();

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let mut session = crate::Session::spawn(size()).expect("could not spawn zsh");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);

    let mut now_ms = 0u32;
    let mut pump_until = |session: &mut crate::Session, done: &dyn Fn(&crate::Session) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            now_ms = now_ms.wrapping_add(5);
            session.pump(now_ms);
            if done(session) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the zsh diagnostic did not reach its next prompt");
    };
    pump_until(&mut session, &|session| {
        session.edit_line().is_some()
            && session
                .command_blocks()
                .next_back()
                .is_some_and(|block| block.input_start.is_some() && block.exit_code.is_none())
    });

    for (command, status) in [(b"false\r".as_slice(), 1), (b"true\r".as_slice(), 0)] {
        let running = session.command_blocks().next_back().unwrap().id;
        assert!(session.write(command), "the command was not queued");
        pump_until(&mut session, &|session| {
            session
                .command_blocks()
                .find(|block| block.id == running)
                .is_some_and(|block| block.exit_code == Some(status))
                && session
                    .command_blocks()
                    .next_back()
                    .is_some_and(|block| block.id != running && block.input_start.is_some())
                && session.edit_line().is_some()
        });
    }

    let completed: Vec<_> = session
        .command_blocks()
        .filter(|block| block.exit_code.is_some())
        .collect();
    assert_eq!(
        completed.len(),
        2,
        "expected the false and true command blocks"
    );
    for block in completed {
        let row = session
            .viewport_row(block.prompt_start.line)
            .expect("the completed prompt scrolled out of the test viewport");
        let semantic = crate::GridSource::row_semantic(&session, row);
        assert_ne!(
            semantic.flags & crate::row_flags::PROMPT,
            0,
            "OSC 133 A no longer marks the completed prompt row: {block:?}"
        );
        assert_ne!(
            semantic.flags & crate::row_flags::COMPLETE,
            0,
            "the prompt row lost its completion status: {block:?}"
        );
        assert_eq!(
            semantic.flags & crate::row_flags::FAILED != 0,
            block.exit_code != Some(0),
            "the prompt row carries the wrong success/failure state: {block:?}"
        );
        let glyph = crate::GridSource::cell(&session, block.prompt_start.col, row)
            .expect("OSC 133 A points at an empty cell instead of the prompt chevron");
        assert_eq!(
            glyph.ch, '\u{276f}',
            "OSC 133 A points at {:?}, not the visible prompt chevron",
            glyph.ch
        );
    }
    let _ = fs::remove_dir_all(&home);
}

/// A startup file is allowed to print a partial line. zsh normally decorates that line
/// with its `%` prompt-spacer before the first prompt; the dock must not preserve the
/// decoration in the primary buffer, while the user's actual output remains untouched.
#[test]
fn a_partial_startup_line_does_not_leave_a_percent_in_history() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let home = scratch_dir("zsh-partial-startup-line");
    fs::write(
        home.join(".zshrc"),
        "PROMPT_EOL_MARK='CUSTOM-%-MARK'; printf mt-startup-probe",
    )
    .unwrap();

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let mut session = crate::Session::spawn(size()).expect("could not spawn zsh");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut now_ms = 0u32;
    while Instant::now() < deadline && session.edit_line().is_none() {
        now_ms = now_ms.wrapping_add(5);
        session.pump(now_ms);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        session.edit_line().is_some(),
        "zsh never reached its prompt"
    );

    let mut buffer = String::new();
    for line in session.line_range() {
        if let Some(line) = session.absolute_line(line) {
            line.write_text(0, crate::GridSource::cols(&session), &mut buffer);
            buffer.push('\n');
        }
    }
    assert!(
        buffer.contains("mt-startup-probe"),
        "the user's partial startup output was lost: {buffer:?}"
    );
    assert!(
        !buffer.contains('%'),
        "zsh's first prompt spacer leaked into terminal history: {buffer:?}"
    );

    assert!(
        session.write(b"print -r -- EOL_SET=${+PROMPT_EOL_MARK} EOL=${PROMPT_EOL_MARK-}\r"),
        "the restoration probe was not queued"
    );
    let restored = Instant::now() + Duration::from_secs(10);
    while Instant::now() < restored {
        now_ms = now_ms.wrapping_add(5);
        session.pump(now_ms);
        buffer.clear();
        for line in session.line_range() {
            if let Some(line) = session.absolute_line(line) {
                line.write_text(0, crate::GridSource::cols(&session), &mut buffer);
                buffer.push('\n');
            }
        }
        if buffer.contains("EOL_SET=1 EOL=CUSTOM-%-MARK") {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        buffer.contains("EOL_SET=1 EOL=CUSTOM-%-MARK"),
        "the user's PROMPT_EOL_MARK was not restored before the first command: {buffer:?}"
    );
    let _ = fs::remove_dir_all(home);
}

#[test]
fn a_readonly_prompt_marker_is_suppressed_only_for_startup() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let home = scratch_dir("zsh-readonly-prompt-marker");
    fs::write(
        home.join(".zshrc"),
        "typeset -gr PROMPT_EOL_MARK='READONLY-%'; setopt prompt_sp; printf mt-readonly-probe",
    )
    .unwrap();

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let mut session = crate::Session::spawn(size()).expect("could not spawn zsh");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut now_ms = 0u32;
    while Instant::now() < deadline && session.edit_line().is_none() {
        now_ms = now_ms.wrapping_add(5);
        session.pump(now_ms);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        session.edit_line().is_some(),
        "zsh never reached its prompt"
    );

    let mut buffer = String::new();
    for line in session.line_range() {
        if let Some(line) = session.absolute_line(line) {
            line.write_text(0, crate::GridSource::cols(&session), &mut buffer);
            buffer.push('\n');
        }
    }
    assert!(
        buffer.contains("mt-readonly-probe"),
        "the user's readonly-marker startup output was lost: {buffer:?}"
    );
    assert!(
        !buffer.contains('%'),
        "the readonly prompt marker leaked into startup history: {buffer:?}"
    );

    assert!(
        session.write(b"print -r -- SP=$options[promptsp] TYPE=${(t)PROMPT_EOL_MARK}\r"),
        "the readonly restoration probe was not queued"
    );
    let restored = Instant::now() + Duration::from_secs(10);
    while Instant::now() < restored {
        now_ms = now_ms.wrapping_add(5);
        session.pump(now_ms);
        buffer.clear();
        for line in session.line_range() {
            if let Some(line) = session.absolute_line(line) {
                line.write_text(0, crate::GridSource::cols(&session), &mut buffer);
                buffer.push('\n');
            }
        }
        if buffer.contains("SP=on TYPE=scalar-readonly") {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        buffer.contains("SP=on TYPE=scalar-readonly"),
        "PROMPT_SP or the readonly marker type was not restored: {buffer:?}"
    );
    let _ = fs::remove_dir_all(home);
}

/// Some configs replace `fpath` wholesale. The stock add-zle helper then cannot load,
/// but the dock must still reach its first report, preserve an existing user widget and
/// restore the startup-only prompt-spacer suppression.
#[test]
fn zsh_line_editor_fallback_survives_a_missing_function_path() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let home = scratch_dir("zsh-missing-function-path");
    fs::write(
        home.join(".zshrc"),
        "fpath=(/definitely/missing)\n\
         PROMPT_EOL_MARK='CUSTOM-MARK'\n\
         typeset -gi MT_USER_LINE_INIT=0\n\
         _mt_user_line_init() { MT_USER_LINE_INIT=1; }\n\
         zle -N zle-line-init _mt_user_line_init\n\
         printf mt-fallback-probe",
    )
    .unwrap();

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let mut session = crate::Session::spawn(size()).expect("could not spawn zsh");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut now_ms = 0u32;
    while Instant::now() < deadline && session.edit_line().is_none() {
        now_ms = now_ms.wrapping_add(5);
        session.pump(now_ms);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        session.edit_line().is_some(),
        "the direct ZLE fallback never reported the first edit line"
    );
    assert!(
        session.write(b"print -r -- FALLBACK=$MT_USER_LINE_INIT MARK=${PROMPT_EOL_MARK-unset}\r"),
        "the fallback probe was not queued"
    );

    let restored = Instant::now() + Duration::from_secs(10);
    let mut buffer = String::new();
    while Instant::now() < restored {
        now_ms = now_ms.wrapping_add(5);
        session.pump(now_ms);
        buffer.clear();
        for line in session.line_range() {
            if let Some(line) = session.absolute_line(line) {
                line.write_text(0, crate::GridSource::cols(&session), &mut buffer);
                buffer.push('\n');
            }
        }
        if buffer.contains("FALLBACK=1 MARK=CUSTOM-MARK") {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        buffer.contains("mt-fallback-probe"),
        "the user's partial startup output was lost: {buffer:?}"
    );
    assert!(
        !buffer.contains('%'),
        "the direct fallback leaked zsh's prompt spacer: {buffer:?}"
    );
    assert!(
        buffer.contains("FALLBACK=1 MARK=CUSTOM-MARK"),
        "the fallback lost the user's widget or prompt marker: {buffer:?}"
    );
    let _ = fs::remove_dir_all(home);
}

/// The whole point of loading the user's own files: what they configured is there, and
/// what their theme paints is not.
///
/// The fake config does the three things a real one does that this design has to
/// survive — it exports a variable, defines an alias, and installs a prompt theme that
/// both assigns `PROMPT` and rebuilds it from a `precmd`. It also assigns
/// `precmd_functions` *wholesale*, which is what would strip the integration's own
/// hooks if the integration were loaded before it rather than after.
#[test]
fn a_zsh_session_gets_the_users_config_and_none_of_their_prompt() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let home = scratch_dir("zsh-user-config");
    fs::write(
        home.join(".zshrc"),
        "export MT_PROBE_TOKEN=probe-token-value\n\
         alias mtprobe='printf MT_ALIAS_OK\\n'\n\
         alias ls='printf USER_LS\\n'\n\
         my_own_widget() { :; }\n\
         zle -N my_own_widget\n\
         bindkey '^[[A' my_own_widget\n\
         _fake_theme_precmd() { PROMPT='FAKE_THEME_PROMPT> '; RPROMPT='FAKE_RIGHT'; }\n\
         PROMPT='FAKE_THEME_PROMPT> '\n\
         precmd_functions=(_fake_theme_precmd)\n",
    )
    .unwrap();
    // A variable exported from `.zshenv` has to arrive too — it is a different startup
    // phase, read from a different wrapper file.
    fs::write(
        home.join(".zshenv"),
        "export MT_PROBE_ENV=probe-env-value\n",
    )
    .unwrap();

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);

    pty.write(b"printf 'TOKEN=%s ENV=%s\\n' \"$MT_PROBE_TOKEN\" \"$MT_PROBE_ENV\"\n")
        .unwrap();
    let out = read_until(&pty, "TOKEN=probe-token-value", Duration::from_secs(10));
    assert!(
        out.contains("TOKEN=probe-token-value"),
        "the user's exported variable never reached the shell:\n{out}"
    );
    assert!(
        out.contains("ENV=probe-env-value"),
        "the user's `.zshenv` was not read:\n{out}"
    );

    pty.write(b"mtprobe\n").unwrap();
    let aliased = read_until(&pty, "MT_ALIAS_OK", Duration::from_secs(10));
    assert!(
        aliased.contains("MT_ALIAS_OK"),
        "the user's alias never reached the shell:\n{aliased}"
    );

    // The integration survived a wholesale `precmd_functions` assignment, so the
    // command boundaries the pinned input depends on are still reported.
    assert!(
        aliased.contains("\u{1b}]133;"),
        "the user's config stripped the integration's hooks:\n{aliased}"
    );

    // The user aliased `ls`, which the integration also defines as a function. zsh
    // expands an alias when it parses the name, so without aliases turned off while
    // the integration is read, that definition is a syntax error that takes every
    // function after it — and the shell comes up with no integration at all. The
    // alias has to keep working afterwards, too: only that one file is parsed
    // without aliases.
    pty.write(b"ls\n").unwrap();
    let listed = read_until(&pty, "USER_LS", Duration::from_secs(10));
    assert!(
        listed.contains("USER_LS"),
        "the user's `ls` alias did not survive the integration:\n{listed}"
    );

    // A key the user bound themselves stays theirs. The terminal fills gaps in the
    // keymap; it does not rearrange one someone else already arranged.
    pty.write(b"bindkey '^[[A'\n").unwrap();
    let bound = read_until(&pty, "my_own_widget", Duration::from_secs(10));
    assert!(
        bound.contains("my_own_widget"),
        "the terminal overwrote a key the user had bound:\n{bound}"
    );
    // A key they left alone is still ours to use — otherwise "do not clobber" would
    // just mean the terminal silently binds nothing at all, which is how the first
    // version of this shipped past its own tests.
    pty.write(b"bindkey '^[[C'\n").unwrap();
    let right = read_until(&pty, "accept_suggestion", Duration::from_secs(10));
    assert!(
        right.contains("_metalterm_accept_suggestion"),
        "the terminal did not take an untouched Right arrow:\n{right}"
    );

    // Startup is over, so `ZDOTDIR` belongs to the user again. Here they had none, so
    // a plain zsh would have left it unset — and `${ZDOTDIR:-$HOME}`, which is how
    // configs are written, has to resolve to their home rather than our scratch
    // directory. `METALTERM_ZDOTDIR` still points here, for the integration's own use.
    pty.write(b"printf 'ZD=[%s] RESOLVED=[%s] MZ=[%s]\\n' \"${ZDOTDIR-unset}\" \"${ZDOTDIR:-$HOME}\" \"${METALTERM_ZDOTDIR:+set}\"\n")
        .unwrap();
    // Waits on the *last* field's expanded value: `MZ=[%s]` is what the echoed command
    // line carries, so only the shell's own output can contain `MZ=[set]`.
    let zdot = read_until(&pty, "MZ=[set]", Duration::from_secs(10));
    assert!(
        zdot.contains("ZD=[unset]"),
        "ZDOTDIR was left pointing at the wrapper after startup:\n{zdot}"
    );
    assert!(
        zdot.contains(&format!("RESOLVED=[{}]", std::env::var("HOME").unwrap())),
        "`${{ZDOTDIR:-$HOME}}` no longer resolves to the user's home:\n{zdot}"
    );
    assert!(
        zdot.contains("MZ=[set]"),
        "the integration lost its own directory:\n{zdot}"
    );

    let seen = format!("{out}{aliased}");
    assert!(
        !seen.contains("FAKE_THEME_PROMPT"),
        "the user's theme painted its prompt:\n{seen}"
    );
    assert!(
        !seen.contains("FAKE_RIGHT"),
        "the user's theme painted a right-hand prompt:\n{seen}"
    );
    let _ = fs::remove_dir_all(&home);
}

/// zsh reads one file per startup phase and does not fall back to `$HOME` when
/// `ZDOTDIR` is set, so every phase needs a wrapper of its own. Sourcing all four from
/// a single file would run `.zshenv` after `/etc/zshrc` — the wrong order.
#[test]
fn every_zsh_startup_phase_is_mirrored_to_the_users_own_file() {
    for phase in [".zshenv", ".zprofile", ".zlogin"] {
        let wrapper = zsh_phase_wrapper(phase, false);
        assert!(
            wrapper.contains(&format!("source \"$METALTERM_PHASE_DIR/{phase}\"")),
            "{phase} wrapper does not source the user's own file:\n{wrapper}"
        );
        // Their file sees the `ZDOTDIR` it would have seen, and the wrapper gets it
        // back afterwards so the next phase still comes from here.
        assert!(
            wrapper.contains("ZDOTDIR=$METALTERM_PHASE_DIR"),
            "{phase} wrapper does not hand the user's ZDOTDIR to their file:\n{wrapper}"
        );
        assert!(
            wrapper.trim_end().ends_with("unset METALTERM_PHASE_DIR"),
            "{phase} wrapper leaks its scratch variable:\n{wrapper}"
        );
        let restored = wrapper
            .find("ZDOTDIR=${METALTERM_ZDOTDIR:-$ZDOTDIR}")
            .unwrap();
        assert!(
            restored
                > wrapper
                    .find(&format!("source \"$METALTERM_PHASE_DIR/{phase}\""))
                    .unwrap(),
            "{phase} wrapper restores ZDOTDIR before sourcing:\n{wrapper}"
        );
    }
}

#[test]
fn the_child_palette_uses_the_selected_theme_not_parent_stale_values() {
    let mut env = Vec::new();
    let theme = crate::theme::by_key("metalterm").unwrap();
    push_theme_env(&mut env, theme).unwrap();
    let env: Vec<_> = env.iter().map(|v| v.to_str().unwrap()).collect();

    for expected in [
        "MT_THEME=metalterm",
        "MT_BG=#0b0b0f",
        "MT_F=#e2d8c9",
        "MT_D=#75726b",
        "MT_A=#ffb46e",
        "MT_L=#ffd0a2",
        "MT_W=#f0c674",
        "MT_B=#d4826f",
        "MT_OK=#8fa896",
    ] {
        assert!(env.contains(&expected), "missing {expected}: {env:?}");
    }
}

#[test]
fn the_live_shell_palette_file_is_replaced_whole() {
    let path = unique_theme_file(&std::env::temp_dir());
    let metalterm = crate::theme::by_key("metalterm").unwrap();
    let ember = crate::theme::by_key("ember").unwrap();
    write_theme_file(&path, metalterm).unwrap();
    let first = fs::read_to_string(&path).unwrap();
    assert!(first.contains("export MT_THEME='metalterm'"));
    assert!(first.contains("export MT_SHELL_D62='#"));

    write_theme_file(&path, ember).unwrap();
    let second = fs::read_to_string(&path).unwrap();
    assert!(second.contains("export MT_THEME='ember'"));
    assert!(!second.contains("MT_THEME='metalterm'"));
    fs::remove_file(path).unwrap();
}

fn size() -> WinSize {
    WinSize {
        cols: 80,
        rows: 24,
        width_px: 800,
        height_px: 480,
    }
}

/// Reads until `needle` appears or the deadline passes.
/// Reads until `needle`, standing in for the terminal on the queries that block.
///
/// A shell that probes its terminal gets no answer here — the harness drives a bare
/// `Pty`, not the model that would reply — and fish 4.x probes twice before it will
/// read a keystroke. Measured under a pty: unanswered, fish emits 83 bytes of questions
/// and never prints a prompt; with DA1 answered it prints one and then stalls again,
/// silently swallowing anything typed; with the cursor report answered too it runs
/// commands normally.
///
/// Both are answered every time they appear rather than once, because the second round
/// (`ESC[6n ESC[0c`, after the `133;A` marker) repeats the first. bash and zsh ask
/// nothing and read exactly as they did before.
///
/// DA1 gets the reply `term.rs` itself sends, so the shell sees the terminal this
/// project presents. The cursor report is answered `1;1`: nothing here depends on the
/// position, only on an answer arriving.
fn read_until(pty: &Pty, needle: &str, timeout: Duration) -> String {
    const DA1: (&str, &[u8]) = ("\x1b[0c", b"\x1b[?62;22c");
    const CPR: (&str, &[u8]) = ("\x1b[6n", b"\x1b[1;1R");
    let deadline = Instant::now() + timeout;
    let mut out = String::new();
    let (mut served_da1, mut served_cpr) = (0usize, 0usize);
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout_ms = remaining.as_millis().min(50) as libc::c_int;
        if !Pty::wait_readable(pty.raw_fd(), timeout_ms).unwrap_or(false) {
            continue;
        }
        match pty.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.push_str(&String::from_utf8_lossy(&buf[..n]));
                for (query, reply, served) in [
                    (DA1.0, DA1.1, &mut served_da1),
                    (CPR.0, CPR.1, &mut served_cpr),
                ] {
                    while *served < out.matches(query).count() {
                        let _ = pty.write(reply);
                        *served += 1;
                    }
                }
                if out.contains(needle) {
                    break;
                }
            }
            // Readable then empty: the master is non-blocking, so this is "not yet",
            // not the end of the stream.
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
            Err(_) => break,
        }
    }
    out
}

#[test]
fn spawns_a_shell_that_runs_a_command() {
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    // Disable the prompt so the output is predictable, then echo a marker.
    pty.write(b"echo mt-marker-9134\n").unwrap();
    let out = read_until(&pty, "mt-marker-9134", Duration::from_secs(10));
    assert!(
        out.contains("mt-marker-9134"),
        "shell never echoed the marker; got:\n{out}"
    );
}

/// A directory of our own, named so two runs cannot collide.
fn scratch_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The whole point of `spawn_in`: a new pane opens where the old one was.
///
/// Asserted against the directory the child is *actually* in — `/bin/pwd` is
/// `getcwd`, not the inherited `$PWD` — rather than against the call returning `Ok`,
/// which a spawn that quietly ignored the request would also do. Read from the raw
/// master rather than through a grid, so an 80-column window cannot wrap the path
/// out of a single needle.
#[test]
fn spawn_in_starts_the_child_in_the_directory_it_was_given() {
    let dir = scratch_dir("cwd-test");
    // The temp directory is reached through symlinks (`/var` → `/private/var`), and
    // `getcwd` answers with the resolved path.
    let want = fs::canonicalize(&dir).unwrap();
    let want = want.to_str().unwrap().to_string();
    let pty =
        Pty::spawn_in(size(), default_theme(), Some(dir.as_path())).expect("could not spawn a pty");
    pty.write(b"/bin/pwd\n").unwrap();
    let out = read_until(&pty, &want, Duration::from_secs(10));
    assert!(
        out.contains(&want),
        "the child started somewhere else; wanted {want}, got:\n{out}"
    );
    drop(pty);
    let _ = fs::remove_dir_all(&dir);
}

/// A directory that has gone must not sink the spawn — the pane opens wherever the
/// child lands and the shell still runs. Asserted by getting a command out of it: a
/// `Pty` whose child died on the way to `execve` would still be `Ok`.
#[test]
fn a_working_directory_that_no_longer_exists_does_not_sink_the_spawn() {
    let dir = scratch_dir("cwd-gone-test");
    fs::remove_dir_all(&dir).unwrap();
    let pty = Pty::spawn_in(size(), default_theme(), Some(dir.as_path()))
        .expect("a missing directory must not fail the spawn");
    pty.write(b"echo mt-marker-4471\n").unwrap();
    let out = read_until(&pty, "mt-marker-4471", Duration::from_secs(10));
    assert!(
        out.contains("mt-marker-4471"),
        "the shell never echoed the marker; got:\n{out}"
    );
}

/// A `$SHELL` that has gone must fail the spawn, not open a window whose child is
/// already dead. The errno is the child's own — nothing here stats the path first, so
/// a shell removed between a check and the exec would report identically.
///
/// The basename is `zsh` on purpose: the zsh integration then runs, so the failure
/// path is exercised with a theme file and a wrapper directory left to clean up.
#[test]
fn a_shell_that_is_not_there_fails_the_spawn_with_enoent() {
    let missing = PathBuf::from("/nonexistent-metalterm-9134/zsh");
    let err = Pty::spawn_shell(size(), default_theme(), None, missing.as_os_str(), None)
        .err()
        .expect("a shell that does not exist must not spawn");
    assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "wrong error: {err}");
}

/// Measured on this machine rather than assumed: `execve` on a directory is `EACCES`
/// here, not `EISDIR`.
#[test]
fn a_shell_that_is_a_directory_fails_the_spawn() {
    let dir = scratch_dir("exec-dir-test");
    let err = Pty::spawn_shell(size(), default_theme(), None, dir.as_os_str(), None)
        .err()
        .expect("a directory must not spawn");
    assert_eq!(
        err.raw_os_error(),
        Some(libc::EACCES),
        "wrong error for a directory: {err}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The ambiguity this whole channel exists to remove: a child that execs and then dies
/// at once is a *successful* spawn. Only `execve` writes to the pipe, so exec working
/// and the program exiting immediately afterwards still reads as EOF.
#[test]
fn a_program_that_execs_and_exits_at_once_is_still_a_successful_spawn() {
    let pty = Pty::spawn_shell(
        size(),
        default_theme(),
        None,
        std::ffi::OsStr::new("/usr/bin/false"),
        None,
    )
    .expect("exec succeeded, so the spawn must succeed however fast the child exits");
    drop(pty);
}

#[path = "tests/fd_env.rs"]
mod fd_env;
#[path = "tests/history.rs"]
mod history;
#[path = "tests/prompt_hooks.rs"]
mod prompt_hooks;
#[path = "tests/shell_protocol.rs"]
mod shell_protocol;
#[path = "tests/terminfo.rs"]
mod terminfo;
#[path = "tests/zle_hook_cycles.rs"]
mod zle_hook_cycles;
