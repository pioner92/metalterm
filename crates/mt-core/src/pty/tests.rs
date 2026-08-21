use super::*;
use std::time::{Duration, Instant};

/// `R9h-04`: **the fold's guard, and it is not a comparison of two lists.**
///
/// Comparing `settings::INTEGRATED_SHELLS` against `Integration::ALL` would only prove
/// that a copy still matches its copy. What can actually rot is the *other* seam: the
/// row promises a shell evaluates `METALTERM_STARTUP`, and what makes that true is the
/// rc file this file generates for it. So the assertion runs both ways — every shell on
/// the list is one the row promises, **and** the file the fork would write for it
/// really does `eval` the variable. Delete the `eval` from any of the three wrappers
/// and this reddens; add a fourth variant and it will not compile until it has a leaf
/// name and a route.
#[test]
fn every_shell_the_row_promises_writes_an_rc_file_that_evaluates_the_command() {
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
            Integration::Zsh => zsh_interactive_wrapper(),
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
    for bare in ["/bin/tcsh", "/bin/ksh", "/bin/sh", "nu", "", "   "] {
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

/// The shell comes up with the user's own configuration and none of its prompt: their
/// aliases, functions, `PATH` and plugins have nothing to do with painting a prompt,
/// so only the prompt is taken away from them.
#[test]
fn the_zsh_wrapper_loads_the_users_config_but_not_their_prompt() {
    let rc = zsh_interactive_wrapper();
    assert!(
        rc.contains("METALTERM_USER_ZDOTDIR"),
        "the wrapper no longer sources the user's startup files:\n{rc}"
    );
    // §6's two characters and nothing else — a committed row keeps its `❯`, and a
    // right-hand prompt would share the input's row.
    assert!(rc.contains("PROMPT='\u{276f} '"), "wrong prompt:\n{rc}");
    assert!(rc.contains("RPROMPT=''"));
    assert!(rc.contains("metalterm-integration.zsh"));

    // The user's own file first: the integration has to install its hooks *after*
    // anything of theirs that assigns `precmd_functions` wholesale, or OSC 133 and the
    // buffer reports go with it. `~/.metaltermrc` then overrides their file, and the
    // prompt is set after everything so no theme can put its own back.
    let users_rc = rc.find("METALTERM_USER_ZDOTDIR").unwrap();
    let integration = rc.find("metalterm-integration.zsh").unwrap();
    let metaltermrc = rc.find("metaltermrc").unwrap();
    let line_editor = rc.find("_metalterm_setup_line_editor").unwrap();
    let prompt = rc.find("PROMPT='").unwrap();
    assert!(
        users_rc < integration
            && integration < metaltermrc
            && metaltermrc < line_editor
            && line_editor < prompt,
        "wrong order:\n{rc}"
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
    let mut pump_until = |session: &mut crate::Session,
                          done: &dyn Fn(&crate::Session) -> bool| {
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
            && session.command_blocks().next_back().is_some_and(|block| {
                block.input_start.is_some() && block.exit_code.is_none()
            })
    });

    for (command, status) in [(b"false\r".as_slice(), 1), (b"true\r".as_slice(), 0)] {
        let running = session.command_blocks().next_back().unwrap().id;
        assert!(session.write(command), "the command was not queued");
        pump_until(&mut session, &|session| {
            session
                .command_blocks()
                .find(|block| block.id == running)
                .is_some_and(|block| block.exit_code == Some(status))
                && session.command_blocks().next_back().is_some_and(|block| {
                    block.id != running && block.input_start.is_some()
                })
                && session.edit_line().is_some()
        });
    }

    let completed: Vec<_> = session
        .command_blocks()
        .filter(|block| block.exit_code.is_some())
        .collect();
    assert_eq!(completed.len(), 2, "expected the false and true command blocks");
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
    fs::write(home.join(".zshenv"), "export MT_PROBE_ENV=probe-env-value\n").unwrap();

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
        let wrapper = zsh_phase_wrapper(phase);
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
        let restored = wrapper.find("ZDOTDIR=${METALTERM_ZDOTDIR:-$ZDOTDIR}").unwrap();
        assert!(
            restored > wrapper.find(&format!("source \"$METALTERM_PHASE_DIR/{phase}\"")).unwrap(),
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
    let pty = Pty::spawn_in(size(), default_theme(), Some(dir.as_path()))
        .expect("could not spawn a pty");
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
    let err = Pty::spawn_shell(size(), default_theme(), None, missing.as_os_str())
        .err()
        .expect("a shell that does not exist must not spawn");
    assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "wrong error: {err}");
}

/// Measured on this machine rather than assumed: `execve` on a directory is `EACCES`
/// here, not `EISDIR`.
#[test]
fn a_shell_that_is_a_directory_fails_the_spawn() {
    let dir = scratch_dir("exec-dir-test");
    let err = Pty::spawn_shell(size(), default_theme(), None, dir.as_os_str())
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
    )
    .expect("exec succeeded, so the spawn must succeed however fast the child exits");
    drop(pty);
}

/// §7: programs only emit what the terminal claims. If the entry compiled, `TERM`
/// has to name it; if it did not, `TERM` has to understate us rather than name
/// something the child cannot look up — that drops curses programs to `dumb`.
#[test]
fn term_names_an_entry_that_actually_resolves() {
    let term = prepare_terminfo();
    assert!(
        matches!(term, TERM_NAME | TERM_FALLBACK),
        "unexpected TERM {term:?}"
    );
    let found = std::process::Command::new("infocmp")
        .arg(term)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if let Ok(status) = found {
        assert!(status.success(), "TERM={term} does not resolve in the database");
    }
}

/// Scratch `db`/`temp_dir`, never the real `~/.terminfo` — see
/// `install_terminfo_into`'s doc comment for why it takes them as parameters.
fn scratch_terminfo_dirs(label: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "mt-terminfo-cache-test-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = dir.join("db");
    let temp_dir = dir.join("tmp");
    fs::create_dir_all(db.join("x")).unwrap();
    fs::create_dir_all(&temp_dir).unwrap();
    (db, temp_dir)
}

/// When both the compiled entry and the content-hashed source already exist, the
/// cache must skip straight to `Ok` and touch neither — this is the fast path that
/// makes `prepare_terminfo` cheap on every ordinary launch.
///
/// **The entry is planted with `tic` rather than faked with a marker string**, and the
/// difference is `a_damaged_entry_does_not_count_as_compiled`: since the cache reads
/// the names section before trusting a file, a stand-in that is not this entry no
/// longer counts as compiled — it forces exactly the recompile this test is asserting
/// the absence of. The source file is the discriminator that survives, and it is the
/// stronger one: a real run rewrites it before it ever reaches `tic`.
#[test]
fn install_terminfo_skips_recompiling_when_the_content_hash_is_already_cached() {
    let (db, temp_dir) = scratch_terminfo_dirs("skip");
    if !plant_entry(
        &db,
        &temp_dir,
        std::str::from_utf8(include_bytes!("../metalterm.terminfo")).unwrap(),
    ) {
        let _ = fs::remove_dir_all(db.parent().unwrap());
        return; // no tic on this machine
    }
    let source = terminfo_source_path(&temp_dir);
    fs::write(&source, b"SENTINEL-DO-NOT-OVERWRITE").unwrap();

    install_terminfo_into(&db, &temp_dir).expect("cached path must succeed");

    assert_eq!(
        fs::read(&source).unwrap(),
        b"SENTINEL-DO-NOT-OVERWRITE",
        "the cached source was rewritten even though nothing should have run"
    );
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

/// Backdates a file an hour.
///
/// **This is what makes the two tests below reproduce the field**, and it took a
/// bisect to find. `tic`'s refusal to replace an entry filed under an alias is decided
/// by mtime, in the direction nobody guesses: an existing entry *older* than the
/// source is kept and warned about (`alias metalterm multiply defined`), while one
/// dated *later* than the source is silently overwritten. A planted entry is newer
/// than the source `install_terminfo_into` has just written, so without this call the
/// tests measure the overwrite branch — the one that never happens on a real machine,
/// where the alias was compiled long before the build that replaces it.
fn backdate(path: &Path) {
    let stamp = std::time::SystemTime::now() - Duration::from_secs(3600);
    let secs = stamp
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as libc::time_t;
    let times = [
        libc::timeval { tv_sec: secs, tv_usec: 0 },
        libc::timeval { tv_sec: secs, tv_usec: 0 },
    ];
    let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is NUL-terminated and `times` is the two-element array utimes
    // documents.
    assert_eq!(unsafe { libc::utimes(c_path.as_ptr(), times.as_ptr()) }, 0);
}

/// Compiles `body` into `db` under whatever name it declares, the way a build from
/// before the `xterm-` rename left its entry behind.
fn plant_entry(db: &Path, temp_dir: &Path, body: &str) -> bool {
    let source = temp_dir.join("planted.ti");
    fs::write(&source, body).unwrap();
    let Ok(status) = std::process::Command::new("tic")
        .args(["-x", "-o"])
        .arg(db)
        .arg(&source)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    else {
        return false; // no tic on this machine
    };
    assert!(status.success(), "could not plant {body:?}");
    true
}

/// A compiled entry that is not ours must not satisfy the cache. The version left the
/// marker's filename so that unchanged content stops recompiling, and this is what
/// keeps that from also meaning "trust whatever file is at that path forever": a
/// truncated or hand-edited entry used to be washed away by the next version bump.
#[test]
fn a_damaged_entry_does_not_count_as_compiled() {
    let (db, temp_dir) = scratch_terminfo_dirs("damaged");
    if !plant_entry(
        &db,
        &temp_dir,
        std::str::from_utf8(include_bytes!("../metalterm.terminfo")).unwrap(),
    ) {
        let _ = fs::remove_dir_all(db.parent().unwrap());
        return; // no tic on this machine
    }
    // Damaged *where this machine's `tic` actually filed it*: the letter or its hex
    // code is an ncurses build's choice, and planting junk at the other spelling would
    // be planting a file nothing ever reads.
    let path = ["x", "78"]
        .iter()
        .map(|dir| db.join(dir).join(TERM_NAME))
        .find(|path| path.exists())
        .expect("the planted entry went somewhere unexpected");
    // Enough of a header to be read, and the wrong entry inside it.
    fs::write(&path, b"\x1a\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00truncated-junk\0")
        .unwrap();
    fs::write(terminfo_source_path(&temp_dir), include_bytes!("../metalterm.terminfo")).unwrap();

    install_terminfo_into(&db, &temp_dir).expect("a damaged entry must be recompiled");

    assert_eq!(
        compiled_entry_names(&db, TERM_NAME).as_deref(),
        Some(ENTRY_NAMES),
        "the cache trusted a file that was not this entry"
    );
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

/// The same repair on the *cache-hit* path: a database holding the current primary
/// entry beside an older build's `metalterm`, which is what an upgrade performed by a
/// build between the rename and this repair leaves behind. Nothing recompiles there,
/// so a fix that only ran after `tic` would never reach it.
#[test]
fn a_stale_alias_is_replaced_even_when_nothing_needs_recompiling() {
    let (db, temp_dir) = scratch_terminfo_dirs("cached");
    if !plant_entry(
        &db,
        &temp_dir,
        std::str::from_utf8(include_bytes!("../metalterm.terminfo")).unwrap(),
    ) {
        let _ = fs::remove_dir_all(db.parent().unwrap());
        return;
    }
    // The older build's alias lands on top, and the content marker makes the install
    // take its short-circuit — the state this test exists for.
    assert!(plant_entry(&db, &temp_dir, "metalterm|Metalterm,\n\tuse=xterm-256color,\n"));
    fs::write(terminfo_source_path(&temp_dir), include_bytes!("../metalterm.terminfo")).unwrap();
    assert_eq!(
        compiled_entry_names(&db, "metalterm").as_deref(),
        Some("metalterm|Metalterm"),
        "the older build's alias is not in place"
    );

    install_terminfo_into(&db, &temp_dir).expect("the cached path must succeed");

    assert_eq!(
        compiled_entry_names(&db, "metalterm").as_deref(),
        Some(ENTRY_NAMES),
        "a cache hit left the older build's alias in place"
    );
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

/// The upgrade this rename actually meets: a database that already holds the entry an
/// older build installed under `metalterm`.
///
/// `tic` will not replace it — measured, and the reason [`file_the_alias`] exists — so
/// without that step the alias keeps answering with the *old* capabilities while the
/// primary name has the new ones, and a `TERM=metalterm` inherited from a session
/// started before the upgrade quietly gets neither `rep` nor `Smulx`.
#[test]
fn an_older_builds_alias_is_replaced_by_this_entry() {
    let (db, temp_dir) = scratch_terminfo_dirs("alias");
    if !plant_entry(
        &db,
        &temp_dir,
        "metalterm|Metalterm,\n\tuse=xterm-256color,\n",
    ) {
        let _ = fs::remove_dir_all(db.parent().unwrap());
        return;
    }
    assert_eq!(
        compiled_entry_names(&db, "metalterm").as_deref(),
        Some("metalterm|Metalterm"),
        "the older build's entry is not what was planted"
    );
    backdate(&compiled_entry_path(&db, "metalterm", true));

    install_terminfo_into(&db, &temp_dir).expect("install must succeed over an old alias");

    assert_eq!(
        compiled_entry_names(&db, "metalterm").as_deref(),
        Some(ENTRY_NAMES),
        "the alias still answers with the older build's entry"
    );
    assert_eq!(
        compiled_entry_names(&db, TERM_NAME).as_deref(),
        Some(ENTRY_NAMES),
        "the primary name is not this entry"
    );
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

/// The other side of that: a `metalterm` somebody else put there is theirs. The guard
/// is the primary name of the entry already filed, and only this app has ever shipped
/// one whose primary name is `metalterm`.
///
/// **[`file_the_alias`] is called directly rather than through `install_terminfo_into`,
/// and the distinction is the honest scope of the guard.** What this app writes is
/// ours to promise. What `tic` does to a colliding alias is not: measured, `tic` will
/// overwrite a foreign `metalterm` of its own accord whenever that file is dated later
/// than the source being compiled. Asserting through the whole install would be
/// claiming a protection this code cannot give.
#[test]
fn an_entry_this_app_did_not_write_is_left_alone() {
    let (db, temp_dir) = scratch_terminfo_dirs("foreign");
    const FOREIGN: &str = "someone-elses|metalterm|not ours at all";
    // Ours first, so `file_the_alias` has a primary to copy and reaches the guard
    // rather than returning for want of a source; the foreign entry lands on the
    // alias afterwards, which is the state the guard has to recognise.
    if !plant_entry(
        &db,
        &temp_dir,
        std::str::from_utf8(include_bytes!("../metalterm.terminfo")).unwrap(),
    ) {
        let _ = fs::remove_dir_all(db.parent().unwrap());
        return;
    }
    assert!(plant_entry(
        &db,
        &temp_dir,
        &format!("{FOREIGN},\n\tuse=xterm-256color,\n")
    ));
    assert_eq!(
        compiled_entry_names(&db, "metalterm").as_deref(),
        Some(FOREIGN),
        "the planted foreign entry did not survive its own planting"
    );

    file_the_alias(&db);

    assert_eq!(
        compiled_entry_names(&db, "metalterm").as_deref(),
        Some(FOREIGN),
        "an entry this app did not write was overwritten"
    );
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

/// Pins the bug this fix closes: editing `metalterm.terminfo`'s content — with no
/// version bump, exactly what commit 77824d6 did — must cause a recompile.
///
/// Simulated as what a real upgrade leaves behind: a machine that ran a previous
/// binary has an older cache filename sitting in the temp directory, holding whatever
/// was compiled from the pre-edit entry. This test plants every shape
/// `terminfo_source_path` has ever produced (not a fabricated hash) and expects the
/// current, differently-shaped path to be created fresh.
///
/// `assert_ne!` below is the other half of the guarantee this relies on: different
/// content must hash differently, or a content edit could coincidentally collide
/// with what's already cached and this whole mechanism would be moot.
#[test]
fn install_terminfo_recompiles_when_the_entrys_content_has_changed() {
    assert_ne!(
        fnv1a(b"a different, no-longer-shipped terminfo entry"),
        TERMINFO_HASH,
        "fnv1a must actually discriminate different content"
    );

    let (db, temp_dir) = scratch_terminfo_dirs("invalidate");
    fs::write(db.join("x").join(TERM_NAME), b"compiled-marker").unwrap();
    // Both filename shapes this cache has ever used, because a machine upgrading from
    // either must still recompile: the original version-only name, and the
    // version-*and*-hash one that replaced it (and that recompiled on a version bump
    // alone — the reason the version is gone from the name now).
    for legacy in [
        format!(
            "metalterm-terminfo-{}-{}.ti",
            unsafe { libc::getuid() },
            env!("CARGO_PKG_VERSION"),
        ),
        format!(
            "metalterm-terminfo-{}-{}-{:016x}.ti",
            unsafe { libc::getuid() },
            env!("CARGO_PKG_VERSION"),
            TERMINFO_HASH,
        ),
    ] {
        fs::write(
            temp_dir.join(legacy),
            b"the pre-edit entry, compiled by the previous binary",
        )
        .unwrap();
    }

    let Ok(tic_version) = std::process::Command::new("tic")
        .arg("-V")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    else {
        eprintln!("no tic; skipping");
        let _ = fs::remove_dir_all(db.parent().unwrap());
        return;
    };
    assert!(tic_version.success(), "tic -V did not succeed");

    install_terminfo_into(&db, &temp_dir).expect("recompile must succeed");

    let current_source = terminfo_source_path(&temp_dir);
    assert!(
        current_source.exists(),
        "no source was written at the current content's hash — the legacy file was \
         wrongly trusted instead"
    );
    assert_eq!(
        fs::read(&current_source).unwrap(),
        include_bytes!("../metalterm.terminfo"),
        "the written source does not match the currently embedded entry"
    );
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

/// The whole point of the entry. A `metalterm` that lacks these is the same as
/// `xterm-256color`: underline styles stay dead and Neovim never brackets redraws
/// with synchronized output. And the entry must not
/// claim more than `apply_sgr` implements: `Setulc`/`Setulc1`/`ol` (SGR 58/59
/// underline colour) have no arm there, so declaring them would make nvim emit
/// sequences we silently drop — worse than not declaring them at all.
///
/// Compiles the embedded source into its own scratch `TERMINFO` dir rather than
/// going through `install_terminfo`'s real `~/.terminfo`, purely to stay hermetic
/// — this test must never touch the developer's real terminfo database.
#[test]
fn the_entry_declares_the_extended_capabilities_the_terminal_implements() {
    let dir = std::env::temp_dir().join(format!(
        "mt-terminfo-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let source = dir.join("metalterm.ti");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&source, include_bytes!("../metalterm.terminfo")).unwrap();
    let Ok(status) = std::process::Command::new("tic")
        .args(["-x", "-o"])
        .arg(&dir)
        .arg(&source)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    else {
        return; // no tic on this machine
    };
    assert!(status.success(), "tic could not compile the metalterm entry");
    let out = std::process::Command::new("infocmp")
        .env("TERMINFO", &dir)
        .args(["-x", TERM_NAME])
        .output()
        .expect("infocmp");
    let text = String::from_utf8_lossy(&out.stdout);
    // Token-exact, not substring: `text.contains("ol")` would false-hit inside
    // `colors#256`.
    let tokens: std::collections::HashSet<&str> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| s.split('=').next().unwrap_or(s))
        .collect();
    // **`Setulc`/`Setulc1` moved up from the list below by `R7-02c`, and the move is the
    // point.** They sat among the *refusals* because `apply_sgr` had no arm for SGR 58 and
    // dropped the colour; G6 implements it end to end — parser, side table, rule shader —
    // so the entry now tells the truth by declaring them, where before it told the truth
    // by staying silent. This test is what makes either direction a claim somebody checks:
    // advertising an unimplemented capability sends every program down a path we drop
    // (R4e), and *not* advertising an implemented one means neovim never emits the
    // sequence at all, which is the state G6 was filed against.
    //
    // The second row is the batch this entry had been understating since the features
    // themselves landed: strikeout, `REP`, the title, SGR mouse, bracketed paste,
    // focus reporting, the palette reset and the kitty keyboard protocol all work, and
    // all of them were invisible to any program that reads the database first.
    for capability in [
        "E3", "Setulc", "Setulc1", "Smulx", "Su", "Sync", "Tc", //
        "smxx", "rmxx", "rep", "hs", "tsl", "fsl", "dsl", "XM", "xm", "BE", "BD", "PS",
        "PE", "fe", "fd", "kxIN", "kxOUT", "oc", "fullkbd",
    ] {
        assert!(tokens.contains(capability), "{capability} missing from the entry");
    }
    // The alias has to survive too, or a `TERM=metalterm` written down anywhere — an
    // older build's session, an entry installed by hand on a remote host — stops
    // resolving the day the primary name gains its `xterm-` prefix.
    //
    // **Read out of the compiled file, never asked of `infocmp`**, and that is the
    // whole point of this assertion's shape. `TERMINFO=<dir>` is not isolation:
    // ncurses searches it and *then* `$HOME/.terminfo`, so `infocmp -x metalterm`
    // answers from the developer's own database when the scratch entry has no alias
    // at all. Measured — with `|metalterm|` deleted from the source, `tic` wrote only
    // `78/xterm-metalterm` and the `infocmp` spelling of this assertion still exited
    // 0, reading `~/.terminfo/6d/metalterm`. It could not fail, which is not a test.
    assert_eq!(
        compiled_entry_names(&dir, "metalterm").as_deref(),
        Some(ENTRY_NAMES),
        "the `metalterm` alias is not a copy of this entry"
    );
    assert_eq!(
        compiled_entry_names(&dir, TERM_NAME).as_deref(),
        Some(ENTRY_NAMES),
        "the primary name is not this entry"
    );
    // `ol` stays here and it is not the underline-colour reset: no entry on this machine
    // defines it (checked with `infocmp -x` against xterm-direct, tmux-256color and
    // alacritty), and every consumer of `Setulc` emits `\e[59m` literally instead.
    //
    // `RV`/`XR` are refusals of a different kind and belong here for it: `CSI > c` and
    // `CSI > q` are both answered, but ncurses reads the answer through `rv`/`xr`,
    // regular expressions this entry cannot check against our replies. Declaring the
    // query without a pattern that matches leaves a prober waiting out a timeout for
    // an answer it was handed and could not read.
    for capability in [
        "Cr", "Cs", "RV", "XR", "ccc", "flash", "initc", "mc0", "mc4", "mc5",
        "mc5i", "meml", "memu", "ol", "rmm", "smm",
    ] {
        assert!(
            !tokens.contains(capability),
            "{capability} is advertised but Metalterm does not implement it completely"
        );
    }
    let erase_saved = std::process::Command::new("tput")
        .env("TERMINFO", &dir)
        .args(["-T", TERM_NAME, "E3"])
        .output()
        .expect("tput");
    assert!(erase_saved.status.success(), "tput could not expand E3");
    assert_eq!(erase_saved.stdout, b"\x1b[3J", "E3 is not ED 3");
    for (parameter, expected) in [("1", b"\x1b[?2026h"), ("2", b"\x1b[?2026l")] {
        let expanded = std::process::Command::new("tput")
            .env("TERMINFO", &dir)
            .args(["-T", TERM_NAME, "Sync", parameter])
            .output()
            .expect("tput");
        assert!(expanded.status.success(), "tput could not expand Sync");
        assert_eq!(
            expanded.stdout, expected,
            "Sync {parameter} expanded to the wrong DEC mode edge"
        );
    }
    // **The expansions, because declaring a capability is not implementing one.** These
    // are the exact bytes a program reads out of the entry and sends back at us, and they
    // are the bytes `sgr_58_reads_every_form_38_reads` parses and
    // `g6_sgr_58_and_59_agree_with_three_lineages` measures against rio, wezterm and
    // qwertty — so the contract and the parser are pinned to one another here rather than
    // agreeing by inspection. Measured against a real neovim in
    // `tests/nvim_undercurl.rs`, which reads this entry and emits exactly the first of
    // them.
    for (capability, parameter, expected) in [
        ("Setulc", "16711680", &b"\x1b[58:2::255:0:0m"[..]),
        ("Setulc1", "1", &b"\x1b[58:5:1m"[..]),
    ] {
        let expanded = std::process::Command::new("tput")
            .env("TERMINFO", &dir)
            .args(["-T", TERM_NAME, capability, parameter])
            .output()
            .expect("tput");
        assert!(expanded.status.success(), "tput could not expand {capability}");
        assert_eq!(
            expanded.stdout, expected,
            "{capability} {parameter} expanded to something the parser does not read"
        );
    }
    // The same pinning for the capabilities that carry more than one parameter, which
    // are the ones an entry gets subtly wrong. `rep` prints the character once and
    // repeats it `n-1` times, which is what `CSI b`'s arm does with `last_printed`,
    // and `XM` asks for exactly the two modes `Tracking` implements.
    //
    // **`xm` expands with a trailing `;` that our own reports do not carry** —
    // `\x1b[<0;4;5;M` here against `mouse.rs`'s `\x1b[<0;4;5M` — and the difference is
    // deliberate on both sides. Nothing expands `xm` to *generate* bytes: the terminal
    // writes the report itself and ncurses' SGR-1006 reader is hardcoded, so `xm`'s
    // only job is to say which of the mouse encodings to expect. The string is
    // ncurses' own `xterm+sm+1006`, byte-identical to the one Ghostty ships (checked
    // with `infocmp -x -1 xterm-ghostty` against its bundle) — a "corrected" spelling
    // would differ from the one every consumer compares against, and would be
    // measuring our own guess instead of the ecosystem's contract.
    for (capability, parameters, expected) in [
        ("rep", &["65", "5"][..], &b"A\x1b[4b"[..]),
        ("xm", &["3", "4", "0", "1"][..], &b"\x1b[<0;4;5;M"[..]),
        ("XM", &["1"][..], &b"\x1b[?1006;1000h"[..]),
        ("XM", &["0"][..], &b"\x1b[?1006;1000l"[..]),
    ] {
        let expanded = std::process::Command::new("tput")
            .env("TERMINFO", &dir)
            .args(["-T", TERM_NAME, capability])
            .args(parameters)
            .output()
            .expect("tput");
        assert!(expanded.status.success(), "tput could not expand {capability}");
        assert_eq!(
            expanded.stdout, expected,
            "{capability} {parameters:?} expanded to something this terminal does not \
             speak"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

/// `u8` is the shape of the answer to `u9`, and the two have to describe one
/// terminal. The entry inherited `u8=\E[?1;2c` from `xterm-256color` — a VT100 with
/// AVO — while `csi_dispatch` answers `\E[?62;22c`, a VT220 that does ANSI colour, so
/// anything matching the reply against the declared literal never matched. The fix is
/// the pattern form, and this is what stops the literal coming back: the reply is
/// generated by the parser, not typed in here, so a change to either side has to keep
/// them agreeing.
#[test]
fn the_primary_da_answer_has_the_shape_the_entry_declares() {
    let entry = std::str::from_utf8(include_bytes!("../metalterm.terminfo")).unwrap();
    assert!(
        entry.contains("u8=\\E[?%[;0123456789]c,"),
        "the entry no longer declares `u8` as a pattern"
    );

    let mut term = crate::term::Term::new(20, 5);
    term.advance(b"\x1b[c", 0);
    let reply = std::mem::take(&mut term.state.reply);

    let body = reply
        .strip_prefix(b"\x1b[?")
        .and_then(|rest| rest.strip_suffix(b"c"))
        .unwrap_or_else(|| {
            panic!(
                "primary DA answered {:?}, which `\\E[?%[;0123456789]c` cannot match",
                String::from_utf8_lossy(&reply)
            )
        });
    assert!(
        !body.is_empty() && body.iter().all(|b| b.is_ascii_digit() || *b == b';'),
        "primary DA answered {:?}, whose body is not the `;0123456789` set the \
         pattern accepts",
        String::from_utf8_lossy(&reply)
    );
}

/// The scrub is a predicate rather than a `set_var` dance in a test because `$SHELL`
/// already taught this file what process-wide environment mutation costs: it needs a
/// lock, and it makes the test order-dependent. Both directions are pinned here — the
/// dropping matters, and so does the *not* dropping, since one careless prefix would
/// take the user's whole locale with it.
#[test]
fn only_another_terminals_leftovers_are_dropped_from_the_child_environment() {
    for key in [
        "COLUMNS",
        "LINES",
        "TERMCAP",
        "TERM_SESSION_ID",
        "LC_TERMINAL",
        "LC_TERMINAL_VERSION",
        "VTE_VERSION",
        "WINDOWID",
        "ITERM_PROFILE",
        "ITERM_SESSION_ID",
        "GHOSTTY_RESOURCES_DIR",
        "KITTY_WINDOW_ID",
        "ALACRITTY_WINDOW_ID",
        "WEZTERM_PANE",
        "WARP_HONOR_PS1",
        "KONSOLE_VERSION",
        "ZELLIJ",
        "ZELLIJ_SESSION_NAME",
        "TMUX",
        "TMUX_PANE",
        "STY",
        "TERMINOLOGY",
    ] {
        assert!(inherited_lie(key.as_bytes()), "{key} is passed on to the child");
    }
    for key in [
        "PATH", "HOME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "LC_COLLATE", "USER",
        "TMPDIR", "SSH_AUTH_SOCK", "EDITOR", "TERMINFO", "COLUMNS_PER_PAGE",
    ] {
        assert!(!inherited_lie(key.as_bytes()), "{key} is wrongly dropped");
    }
}

#[test]
fn the_child_sees_our_terminal_environment() {
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    pty.write(b"printf 'TP=%s\\n' \"$TERM_PROGRAM\"\n").unwrap();
    let out = read_until(&pty, "TP=metalterm", Duration::from_secs(10));
    assert!(
        out.contains("TP=metalterm"),
        "TERM_PROGRAM not set; got:\n{out}"
    );
}

/// The other half of `term_names_an_entry_that_actually_resolves`: that name has to
/// reach the child. The two are separate failures — the entry can compile perfectly
/// and the variable still not arrive — and only this one goes through a real spawn.
#[test]
fn the_child_sees_the_term_the_entry_was_installed_under() {
    let expected = format!("T={}", prepare_terminfo());
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    pty.write(b"printf 'T=%s\\n' \"$TERM\"\n").unwrap();
    let out = read_until(&pty, &expected, Duration::from_secs(10));
    assert!(out.contains(&expected), "expected {expected}; got:\n{out}");
}

#[test]
fn zsh_loads_a_live_palette_before_the_next_command() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let metalterm = crate::theme::by_key("metalterm").unwrap();
    let ember = crate::theme::by_key("ember").unwrap();
    let pty = Pty::spawn_with_theme(size(), metalterm).expect("could not spawn zsh");
    pty.set_theme(ember).unwrap();
    pty.write(b"printf 'LIVE_THEME=%s\\n' \"$MT_THEME\"\n").unwrap();
    let out = read_until(&pty, "LIVE_THEME=ember", Duration::from_secs(10));
    assert!(out.contains("LIVE_THEME=ember"), "live palette was stale:\n{out}");
}

#[test]
fn zsh_completion_is_ready_before_the_first_command() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    pty.write(b"printf 'COMPDEF=%s\\n' ${+functions[compdef]}\n")
        .unwrap();
    let out = read_until(&pty, "COMPDEF=1", Duration::from_secs(10));
    assert!(out.contains("COMPDEF=1"), "zsh completion was not initialised:\n{out}");
}

#[test]
fn zsh_history_suggestion_reports_and_accepts_without_changing_the_command_early() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    pty.write(b"echo METALTERM_HISTORY_COMPLETION_918273\n")
        .unwrap();
    let _ = read_until(
        &pty,
        "\x1b]7784;buf;0;;\x07",
        Duration::from_secs(10),
    );
    // A test-only widget exposes whether the suggestion leaked into ZLE's display
    // suffix. Metalterm reports its private suffix to the dock; POSTDISPLAY must
    // remain empty or Enter will preserve the unaccepted text in the committed row.
    pty.write(
        b"_metalterm_test_postdisplay() { printf '\\e]7798;postdisplay;%d\\a' ${#POSTDISPLAY}; }; zle -N _metalterm_test_postdisplay; bindkey '^X^P' _metalterm_test_postdisplay\n",
    )
    .unwrap();
    let _ = read_until(
        &pty,
        "\x1b]7784;buf;0;;\x07",
        Duration::from_secs(10),
    );

    let prefix = "echo METALTERM_HISTORY_";
    pty.write(prefix.as_bytes()).unwrap();
    let offered = read_until(
        &pty,
        ";COMPLETION_918273\x07",
        Duration::from_secs(10),
    );
    assert!(
        offered.contains(&format!(";{prefix};COMPLETION_918273\x07")),
        "history was not reported as a separate suffix:\n{offered}"
    );

    pty.write(b"\x18\x10").unwrap();
    let display = read_until(
        &pty,
        "\x1b]7798;postdisplay;0\x07",
        Duration::from_secs(10),
    );
    assert!(
        display.contains("\x1b]7798;postdisplay;0\x07"),
        "history suggestion leaked into the shell grid:\n{display}"
    );

    pty.write(b"\x1b[C").unwrap();
    let accepted = read_until(
        &pty,
        ";echo METALTERM_HISTORY_COMPLETION_918273;\x07",
        Duration::from_secs(10),
    );
    assert!(
        accepted.contains(";echo METALTERM_HISTORY_COMPLETION_918273;\x07"),
        "Right did not accept the history suffix:\n{accepted}"
    );
}

/// Every `OSC 7784;buf` report in `raw`, as `(cursor, text, suggestion)`. The text is
/// escaped on the wire, so its own `;` cannot split a field.
/// The pinned input survives a plugin taking the line-editor hooks away.
///
/// `source ~/.zshrc` in a live shell is the everyday way this happens: oh-my-zsh and
/// prezto both *remove* `zle-line-init` and `zle-line-finish` when their setup runs a
/// second time — ghostty's integration documents the same behaviour. That matters more
/// here than there, because the terminal drops the edit line on every `OSC 133;A` and
/// `line-init`'s report is what puts it back: lose that hook once and the input falls
/// into the grid for the rest of the session, on every single command.
///
/// `zle -D` is that removal, without needing oh-my-zsh installed to run the test.
#[test]
fn the_pinned_input_comes_back_after_a_plugin_removes_the_zle_hooks() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    pty.write(b"echo METALTERM_DOCK_BEFORE\n").unwrap();
    let before = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));
    assert!(
        !buffer_reports(&before).is_empty(),
        "no buffer reports before the hooks were removed:\n{before:?}"
    );

    // Exactly what a re-sourced framework does to us.
    pty.write(
        b"zle -D zle-line-init zle-line-finish zle-line-pre-redraw 2>/dev/null; echo METALTERM_HOOKS_GONE\n",
    )
        .unwrap();
    let _ = read_until(&pty, "METALTERM_HOOKS_GONE", Duration::from_secs(10));

    // The next prompt has to have healed itself: `precmd` outlives the removal, and it
    // runs before `line-init` would have. Typing must reach the dock again.
    pty.write(b"echo METALTERM_DOCK_AFTER").unwrap();
    let after = read_until(&pty, "METALTERM_DOCK_AFTER", Duration::from_secs(10));
    let typed: Vec<_> = buffer_reports(&after)
        .into_iter()
        .filter(|(_, text, _)| text.contains("METALTERM_DOCK_AFTER"))
        .collect();
    assert!(
        !typed.is_empty(),
        "the dock never got the typed line back after the hooks were removed:\n{after:?}"
    );
}

fn buffer_reports(raw: &str) -> Vec<(&str, &str, &str)> {
    raw.split("\x1b]7784;buf;")
        .skip(1)
        .filter_map(|rest| rest.split('\x07').next())
        .map(|body| {
            let mut field = body.splitn(3, ';');
            (
                field.next().unwrap_or(""),
                field.next().unwrap_or(""),
                field.next().unwrap_or(""),
            )
        })
        .collect()
}

/// A history suffix belongs to the line it was offered on, and Enter ends that line.
///
/// `line-finish` says the buffer is gone, but the suffix that was offered against it
/// is separate state — and the next prompt's `line-init` reports before any redraw
/// hook has run to clear it. Republished against an empty buffer, the dock drew it
/// under §6's empty-prompt hint, half a cell out of phase.
#[test]
fn a_history_suffix_does_not_survive_into_the_next_prompt() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    pty.write(b"echo METALTERM_STALE_SUFFIX_4471\n").unwrap();
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

    // A strict prefix of that history entry, so a suffix is on offer when Enter lands.
    pty.write(b"echo METALTERM_STALE").unwrap();
    let offered = read_until(
        &pty,
        ";echo METALTERM_STALE;_SUFFIX_4471\x07",
        Duration::from_secs(10),
    );
    assert!(
        offered.contains(";echo METALTERM_STALE;_SUFFIX_4471\x07"),
        "the setup never got a suffix to leave behind:\n{offered}"
    );

    // No needle: drain a fixed window, because the report this is about is one the
    // shell should never send.
    pty.write(b"\r").unwrap();
    let next = read_until(&pty, "\u{0}", Duration::from_secs(3));
    let stale: Vec<_> = buffer_reports(&next)
        .into_iter()
        .filter(|(_, text, suggestion)| text.is_empty() && !suggestion.is_empty())
        .collect();
    assert!(
        stale.is_empty(),
        "the previous line's suffix was reported against an empty buffer: {stale:?}"
    );
}

#[test]
fn zsh_tab_completes_git_subcommands_through_the_real_line_editor() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    pty.write(b"git st\t").unwrap();
    let choices = read_until(&pty, "stripspace", Duration::from_secs(10));
    assert!(
        choices.contains("stash") && choices.contains("status"),
        "Tab did not open git's semantic candidates:\n{choices}"
    );

    // Enter accepts the highlighted completion; it does not run the command from
    // menu-select. The redraw hook then reports the final BUFFER to the custom dock.
    pty.write(b"\r").unwrap();
    let accepted = read_until(&pty, ";git sta", Duration::from_secs(10));
    assert!(
        accepted.contains(";git sta"),
        "the selected git completion did not reach the edit-line report:\n{accepted}"
    );
}

#[test]
fn the_child_sees_the_window_size() {
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    pty.write(b"printf 'SZ=%sx%s\\n' \"$(tput cols)\" \"$(tput lines)\"\n")
        .unwrap();
    let out = read_until(&pty, "SZ=80x24", Duration::from_secs(10));
    assert!(out.contains("SZ=80x24"), "wrong winsize; got:\n{out}");
}

/// The same contract as zsh's, driven through whichever shell is on the machine.
///
/// The shell is **named**, through the same `spawn_shell` the failing-exec tests above
/// use, and `$SHELL` is left alone. Setting it here is what the first version did, and
/// the restore-afterwards it was careful about does not help: `$SHELL` is process-wide
/// and `cargo test` runs this module in parallel threads, so for as long as this test
/// held the variable at bash, **every zsh test spawning beside it got bash too**. Each
/// of those guards itself with `$SHELL == zsh` and then lets `Pty::spawn` read the
/// variable a second time, which is where the two answers came apart.
///
/// That is not hypothetical — it is what made
/// `a_history_suffix_does_not_survive_into_the_next_prompt` fail about half of all gate
/// runs and 8 of 8 whole-module runs: it drove a bash, which has no ZLE, and spent two
/// ten-second timeouts waiting for a buffer report only zsh's line editor sends. Its
/// own assertion then blamed the setup. Skipped when the shell is not installed rather
/// than failed: this is a statement about our snippet, not about the developer's
/// machine.
fn integration_speaks_osc_133(shell: &str) {
    if !std::path::Path::new(shell).exists() {
        eprintln!("no {shell}; skipping");
        return;
    }
    let pty = Pty::spawn_shell(
        size(),
        default_theme(),
        None,
        std::ffi::OsStr::new(shell),
    )
    .expect("could not spawn a pty");
    let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        prompt.contains("\x1b]133;A\x07") && prompt.contains("\x1b]133;B\x07"),
        "{shell}: initial prompt omitted OSC 133 A/B; got:\n{prompt}"
    );
    pty.write(b"false\r").unwrap();
    let command = read_until(&pty, "\x1b]133;D;1\x07", Duration::from_secs(10));
    assert!(
        command.contains("\x1b]133;C\x07"),
        "{shell}: command start omitted OSC 133 C; got:\n{command}"
    );
    assert!(
        command.contains("\x1b]133;D;1\x07"),
        "{shell}: command completion omitted its status; got:\n{command}"
    );
}

/// Passes against the machine's real `/bin/bash`, which on macOS is 3.2.57.
///
/// Three routes were measured before the one that works, and the record is worth
/// keeping because each fails for a different reason:
///
/// * `--rcfile` on a **login** shell — ignored. An interactive login bash reads
///   `~/.bash_profile`; `--rcfile` replaces `~/.bashrc`, which a login shell never
///   looks at. That is why the spawn drops the leading `-` for bash alone.
/// * `--posix` + `ENV` — the manual's route, and wrong here: a probe of the spawned
///   child showed bash 3.2 expanding `$ENV` *without* the flag and ignoring it *with*
///   it.
/// * `ENV` on a non-login shell — read, but `$ENV` is a posix-mode rule, so it only
///   fired because an earlier hand-run had `BASH_ENV` set as well.
///
/// What ships is non-login plus `--rcfile`, with the wrapper doing the login shell's
/// own work. The `C` marker is a DEBUG trap rather than `PS0`, which is 4.4+.
#[test]
fn bash_integration_emits_osc_133_command_boundaries() {
    integration_speaks_osc_133("/bin/bash");
}

#[test]
fn fish_integration_emits_osc_133_command_boundaries() {
    for candidate in ["/opt/homebrew/bin/fish", "/usr/local/bin/fish"] {
        if std::path::Path::new(candidate).exists() {
            integration_speaks_osc_133(candidate);
            return;
        }
    }
    eprintln!("no fish; skipping");
}

/// `--rcfile` replaces the user's `.bashrc`, so the wrapper has to source it back or
/// starting a bash session through us silently drops the user's whole configuration.
#[test]
fn the_bash_wrapper_sources_the_users_own_rc() {
    let rcfile = prepare_bash_integration().expect("wrapper");
    let text = fs::read_to_string(&rcfile).expect("readable");
    assert!(text.contains(".bashrc"), "the user's rc is not sourced:\n{text}");
    assert!(text.contains(".bash_profile"), "a login shell's rc is not sourced:\n{text}");
    assert!(text.contains("set +o posix"), "posix mode is never turned back off:\n{text}");
    assert!(
        text.contains("metalterm-integration.bash"),
        "the integration itself is not sourced:\n{text}"
    );
}

/// fish reads `vendor_conf.d` out of `XDG_DATA_DIRS` on its own — that is the whole
/// mechanism, and the path shape is the contract.
#[test]
fn the_fish_snippet_lands_where_fish_looks_for_it() {
    let dir = prepare_fish_integration().expect("data dir");
    assert!(
        dir.join("fish").join("vendor_conf.d").join("metalterm.fish").exists(),
        "nothing at {}/fish/vendor_conf.d/metalterm.fish",
        dir.display()
    );
}

#[test]
fn zsh_integration_emits_osc_133_command_boundaries() {
    let shell = std::env::var_os("SHELL").unwrap_or_default();
    if !shell.as_bytes().ends_with(b"/zsh") {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        prompt.contains("\x1b]133;A\x07") && prompt.contains("\x1b]133;B\x07"),
        "initial prompt omitted OSC 133 A/B; got:\n{prompt}"
    );

    pty.write(b"false\r").unwrap();
    let command = read_until(&pty, "\x1b]133;D;1\x07", Duration::from_secs(10));
    assert!(
        command.contains("\x1b]133;C\x07"),
        "command start omitted OSC 133 C; got:\n{command}"
    );
    assert!(
        command.contains("\x1b]133;D;1\x07"),
        "command completion omitted its status; got:\n{command}"
    );
}

/// The status bar's path — and the branch it polls git for — come from OSC 7, which
/// bash and fish have always reported and zsh did not, leaving the bar blank however
/// well the 133 markers landed.
#[test]
fn zsh_integration_reports_the_working_directory() {
    let shell = std::env::var_os("SHELL").unwrap_or_default();
    if !shell.as_bytes().ends_with(b"/zsh") {
        return;
    }
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        prompt.contains("\x1b]7;file://"),
        "the prompt reported no working directory; got:\n{prompt}"
    );
}

#[test]
fn resize_reaches_the_child() {
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    // Let the shell settle before resizing.
    pty.write(b"echo ready\n").unwrap();
    read_until(&pty, "ready", Duration::from_secs(10));

    pty.resize(WinSize {
        cols: 120,
        rows: 40,
        width_px: 1200,
        height_px: 800,
    })
    .unwrap();

    pty.write(b"printf 'SZ=%sx%s\\n' \"$(tput cols)\" \"$(tput lines)\"\n")
        .unwrap();
    let out = read_until(&pty, "SZ=120x40", Duration::from_secs(10));
    assert!(
        out.contains("SZ=120x40"),
        "resize did not reach the child; got:\n{out}"
    );
}

#[test]
fn the_child_is_reaped_after_it_exits() {
    let mut pty = Pty::spawn(size()).expect("could not spawn a pty");
    pty.write(b"exit\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = [0u8; 1024];
    while Instant::now() < deadline {
        if pty.try_wait().is_some() {
            return;
        }
        // Drain so the child is not blocked writing.
        if Pty::wait_readable(pty.raw_fd(), 20).unwrap_or(false) {
            let _ = pty.read(&mut buf);
        }
    }
    panic!("child never exited");
}

#[test]
fn the_pty_master_fd_is_close_on_exec() {
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    let flags = unsafe { libc::fcntl(pty.raw_fd(), libc::F_GETFD) };
    assert_eq!(
        flags & libc::FD_CLOEXEC,
        libc::FD_CLOEXEC,
        "pty master must be FD_CLOEXEC so a second tab's exec doesn't inherit it"
    );
}

#[test]
fn an_io_threads_duplicate_fd_is_close_on_exec() {
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    let thread_fd = pty.dup_master().expect("dup_master");
    let flags = unsafe { libc::fcntl(thread_fd.as_raw_fd(), libc::F_GETFD) };
    assert_eq!(
        flags & libc::FD_CLOEXEC,
        libc::FD_CLOEXEC,
        "an I/O thread's duplicate fd must also be FD_CLOEXEC"
    );
}

/// The property the writer thread's whole shutdown story rests on: no wait on this
/// fd is the kernel's to end. A blocking master would park the writer inside
/// `write()` until the child read — which a suspended child never does — and the
/// session could then neither cancel it nor join it.
#[test]
fn the_pty_master_is_non_blocking_for_every_duplicate_of_it() {
    let pty = Pty::spawn(size()).expect("could not spawn a pty");
    let thread_fd = pty.dup_master().expect("dup_master");
    for (what, fd) in [
        ("master", pty.raw_fd()),
        ("duplicate", thread_fd.as_raw_fd()),
    ] {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_eq!(
            flags & libc::O_NONBLOCK,
            libc::O_NONBLOCK,
            "the pty {what} must be O_NONBLOCK so no I/O thread can be parked in the kernel"
        );
    }
}

#[test]
fn lang_defaults_to_utf8_when_absent_from_the_environment() {
    let mut env = Vec::new();
    ensure_lang(&mut env);
    let lang = env.iter().find(|v| v.as_bytes().starts_with(b"LANG="));
    assert_eq!(lang.map(|v| v.as_bytes()), Some(&b"LANG=en_US.UTF-8"[..]));
}

#[test]
fn an_existing_lang_is_left_untouched() {
    let mut env = vec![CString::new("LANG=de_DE.UTF-8").unwrap()];
    ensure_lang(&mut env);
    assert_eq!(env.len(), 1, "an existing LANG must not gain a duplicate entry");
    assert_eq!(env[0].as_bytes(), b"LANG=de_DE.UTF-8");
}

#[test]
fn the_child_environment_carries_exactly_one_lang_entry() {
    let exec = ShellExec::for_shell(&default_shell(), default_theme())
        .expect("shell exec");
    let count = exec
        .env
        .iter()
        .filter(|v| v.as_bytes().starts_with(b"LANG="))
        .count();
    assert_eq!(count, 1, "expected exactly one LANG in the child's environment");
}
