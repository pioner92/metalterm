#![cfg(test)]

use super::*;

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
        assert!(
            inherited_lie(key.as_bytes()),
            "{key} is passed on to the child"
        );
    }
    for key in [
        "PATH",
        "HOME",
        "SHELL",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "LC_COLLATE",
        "USER",
        "TMPDIR",
        "SSH_AUTH_SOCK",
        "EDITOR",
        "TERMINFO",
        "COLUMNS_PER_PAGE",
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
    pty.write(b"printf 'LIVE_THEME=%s\\n' \"$MT_THEME\"\n")
        .unwrap();
    let out = read_until(&pty, "LIVE_THEME=ember", Duration::from_secs(10));
    assert!(
        out.contains("LIVE_THEME=ember"),
        "live palette was stale:\n{out}"
    );
}

#[test]
fn zsh_completion_stays_lazy_before_the_first_tab() {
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
    let out = read_until(&pty, "COMPDEF=0", Duration::from_secs(10));
    assert!(
        out.contains("COMPDEF=0"),
        "zsh completion was initialised before Tab asked for it:\n{out}"
    );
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
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));
    // A test-only widget exposes whether the suggestion leaked into ZLE's display
    // suffix. Metalterm reports its private suffix to the dock; POSTDISPLAY must
    // remain empty or Enter will preserve the unaccepted text in the committed row.
    pty.write(
        b"_metalterm_test_postdisplay() { printf '\\e]7798;postdisplay;%d\\a' ${#POSTDISPLAY}; }; zle -N _metalterm_test_postdisplay; bindkey '^X^P' _metalterm_test_postdisplay\n",
    )
    .unwrap();
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

    let prefix = "echo METALTERM_HISTORY_";
    pty.write(prefix.as_bytes()).unwrap();
    let offered = read_until(&pty, ";COMPLETION_918273\x07", Duration::from_secs(10));
    assert!(
        offered.contains(&format!(";{prefix};COMPLETION_918273\x07")),
        "history was not reported as a separate suffix:\n{offered}"
    );

    pty.write(b"\x18\x10").unwrap();
    let display = read_until(&pty, "\x1b]7798;postdisplay;0\x07", Duration::from_secs(10));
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
        b"zle -D zle-line-init zle-line-finish zle-line-pre-redraw 2>/dev/null; echo METALTERM_HOOKS_${:-GONE}\n",
    )
        .unwrap();
    // The expanded marker, then the healed prompt's empty report: waiting on the typed
    // literal matched its own tty echo, and the next line was typed before zle read it.
    let _ = read_until(&pty, "METALTERM_HOOKS_GONE", Duration::from_secs(10));
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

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

/// A loaded `add-zle-hook-widget` is available even though `autoload +X` reports failure
/// for an already-defined function. Mistaking that status for "unavailable" selects the
/// direct-wrapper fallback around zsh's `azhw:*` dispatcher. If a deferred plugin then
/// registers another hook, the dispatcher retains Metalterm's wrapper as one of its own
/// hooks and the next repair closes a wrapper -> dispatcher -> wrapper recursion.
#[test]
fn a_preloaded_zle_hook_dispatcher_survives_a_deferred_hook_registration() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh shell; skipping");
        return;
    }
    let home = scratch_dir("zsh-preloaded-zle-hook-dispatcher");
    fs::write(
        home.join(".zshrc"),
        "autoload -Uz add-zle-hook-widget\n\
         _mt_preloaded_line_init() { :; }\n\
         _mt_preloaded_line_finish() { :; }\n\
         _mt_preloaded_line_pre_redraw() { :; }\n\
         add-zle-hook-widget line-init _mt_preloaded_line_init\n\
         add-zle-hook-widget line-finish _mt_preloaded_line_finish\n\
         add-zle-hook-widget line-pre-redraw _mt_preloaded_line_pre_redraw\n",
    )
    .unwrap();
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        // The generated wrapper evaluates this after `_metalterm_setup_line_editor`,
        // modelling a deferred plugin without adding a plugin dependency to the test.
        startup_command: Some(
            "FUNCNEST=20; \
             _mt_deferred_line_init() { :; }; \
             _mt_deferred_line_finish() { :; }; \
             _mt_deferred_line_pre_redraw() { :; }; \
             add-zle-hook-widget line-init _mt_deferred_line_init; \
             add-zle-hook-widget line-finish _mt_deferred_line_finish; \
             add-zle-hook-widget line-pre-redraw _mt_deferred_line_pre_redraw; \
             _metalterm_install_zle_hooks; _metalterm_install_zle_hooks; \
             typeset -a _mt_line_init_hooks _mt_line_finish_hooks _mt_line_pre_redraw_hooks; \
             zstyle -a zle-line-init widgets _mt_line_init_hooks; \
             zstyle -a zle-line-finish widgets _mt_line_finish_hooks; \
             zstyle -a zle-line-pre-redraw widgets _mt_line_pre_redraw_hooks; \
             print -r -- \"MT_ZLE_INIT_HOOKS=${(j:,:)_mt_line_init_hooks}\"; \
             print -r -- \"MT_ZLE_FINISH_HOOKS=${(j:,:)_mt_line_finish_hooks}\"; \
             print -r -- \"MT_ZLE_REDRAW_HOOKS=${(j:,:)_mt_line_pre_redraw_hooks}\""
                .to_owned(),
        ),
        input_dock: true,
    };

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn the zle dispatcher repro");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);
    let first_report = "\x1b]7784;buf;0;;\x07";
    let out = read_until(&pty, first_report, Duration::from_secs(3));
    drop(pty);
    let _ = fs::remove_dir_all(home);

    assert!(
        !out.contains("maximum nested function level reached"),
        "the deferred hook closed a recursive ZLE wrapper chain:\n{out:?}"
    );
    assert!(
        out.contains(first_report),
        "the preloaded dispatcher never reached the Input Dock's first buffer report:\n{out:?}"
    );
    for (marker, preloaded, deferred, report, wrapper) in [
        (
            "MT_ZLE_INIT_HOOKS=",
            "_mt_preloaded_line_init",
            "_mt_deferred_line_init",
            "_metalterm_report_line_init",
            "_metalterm_zle_line_init",
        ),
        (
            "MT_ZLE_FINISH_HOOKS=",
            "_mt_preloaded_line_finish",
            "_mt_deferred_line_finish",
            "_metalterm_report_done",
            "_metalterm_zle_line_finish",
        ),
        (
            "MT_ZLE_REDRAW_HOOKS=",
            "_mt_preloaded_line_pre_redraw",
            "_mt_deferred_line_pre_redraw",
            "_metalterm_report_buffer",
            "_metalterm_zle_line_pre_redraw",
        ),
    ] {
        let hooks = out
            .lines()
            .find(|line| line.contains(marker))
            .unwrap_or_else(|| panic!("the preloaded dispatcher did not expose {marker}"));
        assert!(
            hooks.contains(preloaded) && hooks.contains(deferred) && hooks.contains(report),
            "the composed dispatcher dropped one of its owners: {hooks:?}"
        );
        for owner in [preloaded, deferred, report] {
            assert_eq!(
                hooks.matches(owner).count(),
                1,
                "the dispatcher registered {owner} more than once: {hooks:?}"
            );
        }
        assert!(
            !hooks.contains(wrapper),
            "the direct fallback wrapper leaked into the dispatcher: {hooks:?}"
        );
    }
}

/// Loading the helper and creating its dispatcher are separate states. The loaded-but-unused
/// state must take the helper path too, or the first plugin that uses it will preserve our
/// direct fallback as a dispatcher hook.
#[test]
fn a_preloaded_zle_hook_helper_composes_when_its_dispatcher_does_not_exist_yet() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh shell; skipping");
        return;
    }
    let home = scratch_dir("zsh-preloaded-zle-hook-helper");
    fs::write(home.join(".zshrc"), "autoload -Uz +X add-zle-hook-widget\n").unwrap();
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some(
            "FUNCNEST=20; _mt_deferred_line_init() { :; }; \
             add-zle-hook-widget line-init _mt_deferred_line_init; \
             typeset -a _mt_line_init_hooks; \
             zstyle -a zle-line-init widgets _mt_line_init_hooks; \
             print -r -- \"MT_UNUSED_HELPER_HOOKS=${(j:,:)_mt_line_init_hooks}\""
                .to_owned(),
        ),
        input_dock: true,
    };

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn the loaded helper repro");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);
    let first_report = "\x1b]7784;buf;0;;\x07";
    let out = read_until(&pty, first_report, Duration::from_secs(3));
    drop(pty);
    let _ = fs::remove_dir_all(home);

    assert!(
        !out.contains("maximum nested function level reached") && out.contains(first_report),
        "the loaded helper did not compose with a deferred first user:\n{out:?}"
    );
    let hooks = out
        .lines()
        .find(|line| line.contains("MT_UNUSED_HELPER_HOOKS="))
        .expect("the new dispatcher did not expose its hook list");
    assert!(
        hooks.contains("_mt_deferred_line_init")
            && hooks.contains("_metalterm_report_line_init")
            && !hooks.contains("_metalterm_zle_line_init"),
        "the loaded helper selected the direct-wrapper path: {hooks:?}"
    );
}

/// A real missing-`fpath` fallback can later become a normal dispatcher when a plugin
/// restores the function path. Migration must remove Metalterm's wrapper, retain the user
/// widget it called, and run that user widget exactly once.
#[test]
fn a_late_zle_hook_helper_cleanly_migrates_the_direct_fallback() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh shell; skipping");
        return;
    }
    let home = scratch_dir("zsh-late-zle-hook-helper");
    fs::write(
        home.join(".zshrc"),
        "typeset -ga MT_SAVED_FPATH=(\"${fpath[@]}\")\n\
         fpath=(/definitely/missing)\n\
         typeset -gi MT_USER_INIT_CALLS=0\n\
         _mt_user_line_init() { (( ++MT_USER_INIT_CALLS )); }\n\
         _mt_user_line_finish() { :; }\n\
         _mt_user_line_pre_redraw() { :; }\n\
         zle -N zle-line-init _mt_user_line_init\n\
         zle -N zle-line-finish _mt_user_line_finish\n\
         zle -N zle-line-pre-redraw _mt_user_line_pre_redraw\n",
    )
    .unwrap();
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some(
            "fpath=(\"${MT_SAVED_FPATH[@]}\"); \
             autoload -Uz +X add-zle-hook-widget; \
             _mt_deferred_line_init() { :; }; \
             _mt_deferred_line_finish() { :; }; \
             _mt_deferred_line_pre_redraw() { :; }; \
             add-zle-hook-widget line-init _mt_deferred_line_init; \
             add-zle-hook-widget line-finish _mt_deferred_line_finish; \
             add-zle-hook-widget line-pre-redraw _mt_deferred_line_pre_redraw; \
             _mt_probe_migrated_hooks() { \
               local -a init_hooks finish_hooks redraw_hooks; \
               zstyle -a zle-line-init widgets init_hooks; \
               zstyle -a zle-line-finish widgets finish_hooks; \
               zstyle -a zle-line-pre-redraw widgets redraw_hooks; \
               print -r -- \"MT_MIGRATED_INIT_HOOKS=${(j:,:)init_hooks}\"; \
               print -r -- \"MT_MIGRATED_FINISH_HOOKS=${(j:,:)finish_hooks}\"; \
               print -r -- \"MT_MIGRATED_REDRAW_HOOKS=${(j:,:)redraw_hooks}\"; \
               _mt_after_line_init() { \
                 print -r -- \"MT_USER_INIT_CALLS=$MT_USER_INIT_CALLS\"; \
               }; \
               add-zle-hook-widget line-init _mt_after_line_init; \
               precmd_functions=(${precmd_functions:#_mt_probe_migrated_hooks}); \
             }; \
             precmd_functions+=(_mt_probe_migrated_hooks)"
                .to_owned(),
        ),
        input_dock: true,
    };

    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn the fallback migration repro");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);
    let out = read_until(&pty, "MT_USER_INIT_CALLS=1", Duration::from_secs(3));
    drop(pty);
    let _ = fs::remove_dir_all(home);

    assert!(
        !out.contains("maximum nested function level reached")
            && out.contains("MT_USER_INIT_CALLS=1"),
        "fallback migration recursed, dropped, or duplicated the user widget:\n{out:?}"
    );
    for (marker, user, deferred, report, wrapper) in [
        (
            "MT_MIGRATED_INIT_HOOKS=",
            "_mt_user_line_init",
            "_mt_deferred_line_init",
            "_metalterm_report_line_init",
            "_metalterm_zle_line_init",
        ),
        (
            "MT_MIGRATED_FINISH_HOOKS=",
            "_mt_user_line_finish",
            "_mt_deferred_line_finish",
            "_metalterm_report_done",
            "_metalterm_zle_line_finish",
        ),
        (
            "MT_MIGRATED_REDRAW_HOOKS=",
            "_mt_user_line_pre_redraw",
            "_mt_deferred_line_pre_redraw",
            "_metalterm_report_buffer",
            "_metalterm_zle_line_pre_redraw",
        ),
    ] {
        let hooks = out
            .lines()
            .find(|line| line.contains(marker))
            .unwrap_or_else(|| panic!("the migrated dispatcher did not expose {marker}"));
        assert!(
            hooks.contains(user)
                && hooks.contains(deferred)
                && hooks.contains(report)
                && !hooks.contains(wrapper),
            "fallback migration lost an owner or retained its wrapper: {hooks:?}"
        );
        for owner in [user, deferred, report] {
            assert_eq!(
                hooks.matches(owner).count(),
                1,
                "fallback migration registered {owner} more than once: {hooks:?}"
            );
        }
    }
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
fn zsh_lazy_completion_survives_err_return_and_a_user_shift_tab_binding() {
    if std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        != Some(std::ffi::OsStr::new("zsh"))
    {
        return;
    }
    let home = scratch_dir("zsh-err-return-lazy-completion");
    std::fs::write(
        home.join(".zshrc"),
        "_user_shift_tab() { zle redisplay; }\n\
         zle -N _user_shift_tab\n\
         bindkey '^[[Z' _user_shift_tab\n\
         setopt ERR_RETURN\n",
    )
    .unwrap();
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);
    let initial = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));
    assert!(
        initial.contains("\x1b]7784;buf;0;;\x07"),
        "ERR_RETURN aborted the line-editor integration during startup:\n{initial}"
    );

    pty.write(b"git st\t").unwrap();
    let choices = read_until(&pty, "stripspace", Duration::from_secs(10));
    assert!(
        choices.contains("stash") && choices.contains("status"),
        "ERR_RETURN or the user Shift-Tab binding aborted lazy completion:\n{choices}"
    );
    let _ = std::fs::remove_dir_all(home);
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
        None,
    )
    .expect("could not spawn a pty");
    let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        prompt.contains("\x1b]133;A;cl=line") && prompt.contains("\x1b]133;B\x07"),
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

/// Drives a bare PTY through the same terminal-query loop as `Session::pump`.
/// Unlike `read_until`, replies are generated by `Term` in the exact order the child
/// asked for them. Fish's click mapping retains the cursor-position report, so serving a
/// later DA reply first would erase the absolute viewport origin and make every click a
/// deliberate no-op.
fn read_until_with_term(
    pty: &Pty,
    term: &mut crate::Term,
    needle: &str,
    timeout: Duration,
) -> String {
    read_until_term_matches(pty, term, timeout, |_, output| {
        String::from_utf8_lossy(output).contains(needle)
    })
}

fn read_until_term_matches(
    pty: &Pty,
    term: &mut crate::Term,
    timeout: Duration,
    ready: impl Fn(&crate::Term, &[u8]) -> bool,
) -> String {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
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
                out.extend_from_slice(&buf[..n]);
                term.advance(&buf[..n], 0);
                if !term.state.reply.is_empty() {
                    let reply = std::mem::take(&mut term.state.reply);
                    let _ = pty.write(&reply);
                    term.state.reply = reply;
                    term.state.reply.clear();
                }
                if ready(term, &out) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Editor redraws can interleave highlighting and cursor movement with the input.
/// Match the current row immediately before the cursor, not an earlier raw redraw.
fn cursor_follows_text(term: &crate::Term, expected: &str) -> bool {
    let Some(line) = term.absolute_line(term.cursor_line()) else {
        return false;
    };
    let mut painted = Vec::new();
    line.write_chars(0, term.cursor().0, &mut painted);
    painted.ends_with(&expected.chars().collect::<Vec<_>>())
}

#[test]
fn painted_input_wait_accepts_fragmented_highlighting() {
    const INPUT: &str = "echo MT_AC | str reverse";
    let redraw = b"$ \x1b[1;36mecho\x1b[0m \x1b[32mMT_AC\x1b[0m \x1b[1;35m|\x1b[0m \x1b[1;36mstr reverse\x1b[0m";
    assert!(!String::from_utf8_lossy(redraw).contains(INPUT));
    for chunk_size in [1, 2, 7, redraw.len()] {
        let mut term = crate::Term::new(80, 24);
        for chunk in redraw.chunks(chunk_size) {
            term.advance(chunk, 0);
        }
        assert!(cursor_follows_text(&term, INPUT), "chunk size {chunk_size}");
        assert!(!cursor_follows_text(&term, "echo MT_ABC | str reverse"));
        // Right-prompt painting temporarily moves away from the input. Only the
        // restored editor cursor supplies the geometry used for the click.
        term.advance(b"\x1b7\x1b[1;58Hright prompt", 0);
        assert!(!cursor_follows_text(&term, INPUT));
        term.advance(b"\x1b8", 0);
        assert!(cursor_follows_text(&term, INPUT));
    }
}

#[test]
fn painted_input_wait_rejects_stale_text_and_wrong_cursor_positions() {
    let mut term = crate::Term::new(80, 24);
    term.advance(b"$ echo MT_AC | str reverse", 0);
    assert!(cursor_follows_text(&term, "echo MT_AC | str reverse"));
    term.advance(b"\x1b[D", 0);
    assert!(!cursor_follows_text(&term, "echo MT_AC | str reverse"));
    term.advance(b"\r\x1b[2K$ echo MT_AC | str revers", 0);
    assert!(!cursor_follows_text(&term, "echo MT_AC | str reverse"));
    term.advance(b"e\r\n$ ", 0);
    assert!(!cursor_follows_text(&term, "echo MT_AC | str reverse"));
    // Per-key readiness must distinguish a painted trailing space too.
    term.advance(b"echo", 0);
    assert!(!cursor_follows_text(&term, "echo "));
    term.advance(b" ", 0);
    assert!(cursor_follows_text(&term, "echo "));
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
fn bash_prompt_click_keys_survive_every_standard_readline_mode() {
    let shell = std::ffi::OsStr::new("/bin/bash");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/bash; skipping");
        return;
    }
    // The startup command deliberately changes mode *after* the integration was sourced.
    // This is the ordering the Settings feature promises and the old current-map-only
    // bindings did not survive.
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some("set -o vi".to_owned()),
        input_dock: false,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn bash for prompt click keymaps");
    let _ = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    pty.write(
        b"for m in emacs-standard vi-insert vi-command; do bind -m \"$m\" -q backward-char; bind -m \"$m\" -q forward-char; done; printf 'BASH_KEYMAPS_%s\\n' DONE\r",
    )
    .unwrap();
    let output = read_until(&pty, "BASH_KEYMAPS_DONE", Duration::from_secs(10));
    assert_eq!(
        output.matches("\\e[27;9;68~").count(),
        3,
        "private Left was not installed in every Readline root:\n{output:?}"
    );
    assert_eq!(
        output.matches("\\e[27;9;67~").count(),
        3,
        "private Right was not installed in every Readline root:\n{output:?}"
    );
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

#[test]
fn fish_native_click_event_moves_the_real_reader_cursor() {
    let Some(shell) = ["/opt/homebrew/bin/fish", "/usr/local/bin/fish"]
        .into_iter()
        .find(|candidate| Path::new(candidate).exists())
    else {
        eprintln!("no fish; skipping");
        return;
    };
    let version = std::process::Command::new(shell)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| {
            text.split_whitespace()
                .find(|word| word.chars().next().is_some_and(|ch| ch.is_ascii_digit()))
                .map(str::to_owned)
        });
    let native_clicks = version
        .as_deref()
        .and_then(|version| version.split_once('.'))
        .and_then(|(major, rest)| {
            Some((
                major.parse::<u32>().ok()?,
                rest.split('.').next()?.parse::<u32>().ok()?,
            ))
        })
        .is_some_and(|(major, minor)| major > 4 || (major == 4 && minor >= 1));
    if !native_clicks {
        eprintln!("fish {version:?} predates native click_events; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: std::ffi::OsString::from(shell),
        // A deterministic two-cell prompt fixes the absolute SGR geometry while still
        // letting fish itself own rendering, click_events and reader cursor movement.
        startup_command: Some(
            "set -g fish_history ''; function fish_prompt; printf '$ '; end; function fish_right_prompt; end"
                .to_owned(),
        ),
        input_dock: false,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn fish for native prompt click");
    let mut term = crate::Term::new(size().cols, size().rows);
    term.apply_metalterm_profile();
    let prompt = read_until_with_term(&pty, &mut term, "\x1b]133;B", Duration::from_secs(10));
    assert!(
        prompt.contains("\x1b]133;A;click_events=1"),
        "installed fish did not advertise native click events:\n{prompt:?}"
    );
    pty.write(b"echo MT_AC").unwrap();
    let typed = read_until_with_term(&pty, &mut term, "MT_AC", Duration::from_secs(10));
    assert!(
        typed.contains("MT_AC"),
        "fish never painted the input: {typed:?}"
    );
    // At the end of the line, the zero-based cursor column is numerically equal to
    // SGR's one-based cell coordinate for the final character. Clicking that cell
    // asks fish to place its reader cursor immediately before the final `C`.
    let (cursor_col, cursor_row) = term.cursor();
    assert_eq!(cursor_col, 12, "unexpected deterministic prompt geometry");
    let click = format!("\x1b[<0;{cursor_col};{}M", cursor_row + 1);
    pty.write(click.as_bytes()).unwrap();
    pty.write(b"B\r").unwrap();
    let output = read_until_with_term(&pty, &mut term, "MT_ABC\r\n", Duration::from_secs(10));
    assert!(
        output.contains("MT_ABC\r\n"),
        "fish ignored the native SGR click or resolved the wrong boundary:\n{output:?}"
    );
    assert!(
        !output.contains("MT_ACB\r\n"),
        "fish left the reader cursor at the end after the click:\n{output:?}"
    );
}

#[test]
fn nushell_native_click_event_moves_the_real_editor_cursor() {
    nushell_native_prompt_click(false);
}

#[test]
fn nushell_native_click_event_after_individual_key_redraws() {
    nushell_native_prompt_click(true);
}

fn nushell_native_prompt_click(individual_keys: bool) {
    let Some(shell) = ["/opt/homebrew/bin/nu", "/usr/local/bin/nu"]
        .into_iter()
        .find(|candidate| Path::new(candidate).exists())
    else {
        eprintln!("no nu; skipping");
        return;
    };
    let version = std::process::Command::new(shell)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok());
    let native_clicks = version
        .as_deref()
        .and_then(|version| version.trim().split_once('.'))
        .and_then(|(major, rest)| {
            Some((
                major.parse::<u32>().ok()?,
                rest.split('.').next()?.parse::<u32>().ok()?,
            ))
        })
        .is_some_and(|(major, minor)| major > 0 || minor >= 111);
    if !native_clicks {
        eprintln!("nushell {version:?} predates native click_events; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: std::ffi::OsString::from(shell),
        // Nushell owns both OSC 133 and its Reedline mouse handling. It deliberately gets
        // no Metalterm integration or startup command: this is the native compatibility
        // path that production uses when `shell.command` names `nu`.
        startup_command: None,
        input_dock: false,
    };
    let pty = Pty::spawn_shell_with_config(
        size(),
        default_theme(),
        Some(Path::new("/private/tmp")),
        &config,
        None,
    )
    .expect("could not spawn nushell for native prompt click");
    let mut term = crate::Term::new(size().cols, size().rows);
    term.apply_metalterm_profile();
    let prompt = read_until_with_term(&pty, &mut term, "\x1b]133;B", Duration::from_secs(15));
    assert!(
        prompt.contains("click_events=1"),
        "installed nushell did not advertise absolute native click events:\n{prompt:?}"
    );
    const INPUT: &str = "echo MT_AC | str reverse";
    const SUFFIX: &str = " | str reverse";
    // Both bulk input and per-key redraws must reach the same live grid. Searching
    // raw PTY output for INPUT times out when Reedline highlights its tokens.
    let prefixes: Vec<_> = if individual_keys {
        (1..=INPUT.len()).collect()
    } else {
        vec![INPUT.len()]
    };
    let mut written = 0;
    for end in prefixes {
        pty.write(&INPUT.as_bytes()[written..end]).unwrap();
        let expected = &INPUT[..end];
        let typed = read_until_term_matches(&pty, &mut term, Duration::from_secs(10), |term, _| {
            cursor_follows_text(term, expected)
        });
        assert!(
            cursor_follows_text(&term, expected),
            "nushell never painted {expected:?} before its editor cursor: {typed:?}"
        );
        written = end;
    }

    let (cursor_col, cursor_row) = term.cursor();
    let clicked_col = cursor_col
        .checked_sub(u16::try_from(SUFFIX.chars().count() + 1).unwrap())
        .expect("typed nushell input must leave its MT_AC cell on the cursor row");
    let plan = term
        .prompt_click_plan(clicked_col, cursor_row)
        .expect("nushell's native prompt click must be accepted on its live input");
    assert_eq!(
        plan.transport,
        crate::PromptClickTransport::ClickEventsAbsolute
    );
    assert_eq!(plan.event_cell, (clicked_col, cursor_row));
    let click = format!(
        "\x1b[<0;{};{}M",
        plan.event_cell.0 + 1,
        plan.event_cell.1 + 1
    );
    pty.write(click.as_bytes()).unwrap();
    pty.write(b"B\r").unwrap();
    // Reversing the value gives command output that is absent from every editor redraw:
    // the intended MT_ABC becomes CBA_TM, while a click ignored at the old end becomes
    // MT_ACB and therefore BCA_TM. This proves execution, not just painted input order.
    let output = read_until_with_term(&pty, &mut term, "CBA_TM", Duration::from_secs(10));
    assert!(
        output.contains("CBA_TM"),
        "nushell ignored the native SGR click or resolved the wrong boundary:\n{output:?}"
    );
    assert!(
        !output.contains("BCA_TM"),
        "nushell left the Reedline cursor at the end after the click:\n{output:?}"
    );
}

/// `--rcfile` replaces the user's `.bashrc`, so the wrapper has to source it back or
/// starting a bash session through us silently drops the user's whole configuration.
#[test]
fn the_bash_wrapper_sources_the_users_own_rc() {
    let rcfile = prepare_bash_integration().expect("wrapper");
    let text = fs::read_to_string(&rcfile).expect("readable");
    assert!(
        text.contains(".bashrc"),
        "the user's rc is not sourced:\n{text}"
    );
    assert!(
        text.contains(".bash_profile"),
        "a login shell's rc is not sourced:\n{text}"
    );
    assert!(
        text.contains("set +o posix"),
        "posix mode is never turned back off:\n{text}"
    );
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
        dir.join("fish")
            .join("vendor_conf.d")
            .join("metalterm.fish")
            .exists(),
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
        prompt.contains("\x1b]133;A;cl=line;mt=click-v1\x07") && prompt.contains("\x1b]133;B\x07"),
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

/// Reproduces the reported bug through a real zsh PTY: Python activation prefixes PS1,
/// while MetalTerm owns the visible prompt. The environment therefore needs its own
/// structured report, and deactivation must withdraw it at the next prompt.
#[test]
fn zsh_reports_python_virtual_environment_activation_and_deactivation() {
    let shell = std::env::var_os("SHELL").unwrap_or_default();
    if !shell.as_bytes().ends_with(b"/zsh") {
        return;
    }
    let root = scratch_dir("zsh-virtual-env");
    let environment = root.join(".venv");
    let bin = environment.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let activate = bin.join("activate");
    fs::write(
        &activate,
        format!(
            "deactivate () {{\n\
               unset VIRTUAL_ENV\n\
               unset VIRTUAL_ENV_PROMPT\n\
             }}\n\
             VIRTUAL_ENV='{}'\n\
             export VIRTUAL_ENV\n\
             VIRTUAL_ENV_PROMPT='.venv'\n\
             export VIRTUAL_ENV_PROMPT\n\
             if [ -z \"${{VIRTUAL_ENV_DISABLE_PROMPT:-}}\" ]; then\n\
               PS1=\"(.venv) ${{PS1-}}\"\n\
             fi\n",
            environment.display()
        ),
    )
    .unwrap();

    let mut session = crate::Session::spawn(size()).expect("could not spawn zsh");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && session.edit_line().is_none() {
        session.pump(0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        session.edit_line().is_some(),
        "zsh never reached its prompt"
    );

    // Status-bar context is independent of PS1. Environment managers and custom prompts
    // routinely set this variable precisely so activation does not edit their prompt;
    // MetalTerm must still report the active interpreter context.
    session.write(
        format!(
            "export VIRTUAL_ENV_DISABLE_PROMPT=20; source '{}'\r",
            activate.display()
        )
        .as_bytes(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && session.virtual_env() != "(.venv)" {
        session.pump(0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        session.virtual_env(),
        "(.venv)",
        "activation report never reached the terminal model"
    );

    session.write(b"deactivate\r");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !session.virtual_env().is_empty() {
        session.pump(0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        session.virtual_env(),
        "",
        "deactivation report never cleared the terminal model"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn zsh_virtual_environment_reports_are_normalized_escaped_and_deduplicated() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let pty =
        Pty::spawn_shell(size(), default_theme(), None, shell, None).expect("could not spawn zsh");
    let empty_report = "\x1b]7786;venv;\x07";
    let initial = read_until(&pty, empty_report, Duration::from_secs(10));
    assert!(
        initial.contains("\x1b]7786;venv;\x07"),
        "the initial prompt did not establish empty environment context:\n{initial:?}"
    );

    pty.write(b"export VIRTUAL_ENV='/private/tmp/work/' VIRTUAL_ENV_PROMPT='  work;copy  '\r")
        .unwrap();
    let escaped_report = "\x1b]7786;venv;(work\\x3bcopy)\x07";
    let active = read_until(&pty, escaped_report, Duration::from_secs(10));
    assert!(
        active.contains(escaped_report),
        "the label was not trimmed, decorated, or escaped:\n{active:?}"
    );

    // Calling the command-boundary reporter again with identical state must be silent;
    // otherwise every prompt would add avoidable PTY traffic.
    pty.write(b"_metalterm_report_virtual_env; printf 'MT_VENV_DEDUPE_%s\\n' READY\r")
        .unwrap();
    let unchanged = read_until(&pty, "MT_VENV_DEDUPE_READY", Duration::from_secs(10));
    assert!(
        !unchanged.contains("\x1b]7786;"),
        "an unchanged environment was reported again:\n{unchanged:?}"
    );

    pty.write(b"export VIRTUAL_ENV_PROMPT='(decorated)'\r")
        .unwrap();
    let decorated_report = "\x1b]7786;venv;(decorated)\x07";
    let decorated = read_until(&pty, decorated_report, Duration::from_secs(10));
    assert!(
        decorated.contains(decorated_report)
            && !decorated.contains("\x1b]7786;venv;((decorated))\x07"),
        "an already-decorated prompt was wrapped twice:\n{decorated:?}"
    );

    // A whitespace-only prompt is not a useful label; the path basename is, including
    // when an environment manager leaves a trailing slash on VIRTUAL_ENV.
    pty.write(b"export VIRTUAL_ENV_PROMPT='   '\r").unwrap();
    let fallback_report = "\x1b]7786;venv;(work)\x07";
    let fallback = read_until(&pty, fallback_report, Duration::from_secs(10));
    assert!(
        fallback.contains(fallback_report),
        "the path basename did not replace an empty custom prompt:\n{fallback:?}"
    );

    pty.write(b"unset VIRTUAL_ENV VIRTUAL_ENV_PROMPT\r")
        .unwrap();
    let inactive = read_until(&pty, empty_report, Duration::from_secs(10));
    assert!(
        inactive.contains("\x1b]7786;venv;\x07"),
        "deactivation did not clear shell context:\n{inactive:?}"
    );
}

#[test]
fn dockless_zsh_does_not_duplicate_the_visible_python_prompt_in_the_status_bar() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some(
            "export VIRTUAL_ENV=/private/tmp/.venv VIRTUAL_ENV_PROMPT=.venv".to_owned(),
        ),
        input_dock: false,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn dockless zsh");
    let prompt = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));

    assert!(
        !prompt.contains("\x1b]7786;"),
        "dockless zsh would draw the environment in both PS1 and chrome:\n{prompt:?}"
    );

    // Exercise the guard itself. Merely observing the initial prompt would also pass if
    // the reporter lost its dockless check, because no line-init hook calls it in this
    // mode. Split the marker so the echoed command cannot satisfy `read_until` early.
    pty.write(b"_metalterm_report_virtual_env; printf 'MT_DOCKLESS_%s\\n' VENV_GUARD\r")
        .unwrap();
    let guarded = read_until(&pty, "MT_DOCKLESS_VENV_GUARD", Duration::from_secs(10));
    assert!(
        !guarded.contains("\x1b]7786;"),
        "the reporter bypassed its dockless guard when called directly:\n{guarded:?}"
    );
}

#[test]
fn private_prompt_click_steps_move_zsh_in_both_dock_modes() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    for input_dock in [false, true] {
        let config = SpawnConfig {
            shell: shell.to_os_string(),
            // Exercise the last ordering boundary too: a startup command may create and
            // select a custom `main` keymap after the user's rc files were sourced.
            startup_command: Some(
                "bindkey -N metalterm-click-e2e emacs; bindkey -A metalterm-click-e2e main"
                    .to_owned(),
            ),
            input_dock,
        };
        let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
            .expect("could not spawn zsh for prompt click");
        let _ = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));

        let mut input = b"echo MT_AC".to_vec();
        input.extend_from_slice(crate::PROMPT_CLICK_LEFT);
        input.extend_from_slice(b"B\r");
        pty.write(&input).unwrap();
        let output = read_until(&pty, "MT_ABC\r\n", Duration::from_secs(10));
        assert!(
            output.contains("MT_ABC\r\n"),
            "dock={input_dock}: private Left did not move the real ZLE cursor:\n{output:?}"
        );
        assert!(
            !output.contains("MT_ACB\r\n"),
            "dock={input_dock}: the click key was ignored and text stayed at the end"
        );
    }
}

/// A terminal-owned selection must be removed by one shell-authoritative edit. The
/// payload uses character offsets, not UTF-8 bytes: deleting the two CJK characters is
/// the case that would expose either byte slicing or a fallback to ordinary Backspace.
#[test]
fn private_selection_delete_removes_the_exact_unicode_range() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: None,
        input_dock: true,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn zsh for selection delete");
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

    let mut input = "echo MT_A日本B".as_bytes().to_vec();
    // Private trigger followed by the selected half-open character range and terminator.
    input.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    input.extend_from_slice(b"9;11~");
    input.push(b'\r');
    pty.write(&input).unwrap();

    let output = read_until(&pty, "MT_AB\r\n", Duration::from_secs(10));
    assert!(
        output.contains("MT_AB\r\n"),
        "the selected Unicode range was not removed atomically:\n{output:?}"
    );
    assert!(
        !output.contains("MT_A日本\r\n"),
        "the selection fell through to one ordinary Backspace"
    );
}

#[test]
fn private_selection_delete_preserves_user_bindings_and_rejects_bad_payloads() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        // The private binding is installed after this creates `main`; the user's real
        // Backspace remains theirs and is the negative control for the special path.
        startup_command: Some(
            "bindkey -N metalterm-delete-e2e emacs; bindkey -A metalterm-delete-e2e main; \
             _mt_user_bs() { BUFFER+=Z; }; zle -N _mt_user_bs; \
             bindkey -M metalterm-delete-e2e '^?' _mt_user_bs; \
             _mt_seed_cut() { CUTBUFFER=KEEP; }; zle -N _mt_seed_cut; \
             bindkey -M metalterm-delete-e2e '^X^K' _mt_seed_cut; \
             _mt_seed_long() { BUFFER='echo MT_MAX'; \
               while (( ${#BUFFER} < 1024 )); do BUFFER+=' '; done; CURSOR=1024; }; \
             zle -N _mt_seed_long; \
             bindkey -M metalterm-delete-e2e '^X^L' _mt_seed_long"
                .to_owned(),
        ),
        input_dock: true,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn zsh for selection-delete controls");
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

    pty.write(b"echo USER_\x7f\r").unwrap();
    let ordinary = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        ordinary.contains("USER_Z\r\n"),
        "ordinary Backspace bypassed the user's binding:\n{ordinary:?}"
    );

    let mut selected = b"echo CUSTOM_ABC".to_vec();
    selected.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    selected.extend_from_slice(b"13;14~\r");
    pty.write(&selected).unwrap();
    let selected_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        selected_output.contains("CUSTOM_AC\r\n") && !selected_output.contains("CUSTOM_AB\r\n"),
        "the private edit did not bypass the user's Backspace in custom main:\n{selected_output:?}"
    );

    let mut undo = b"echo UNDO_ABC".to_vec();
    undo.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    undo.extend_from_slice(b"11;12~\x1f\r");
    pty.write(&undo).unwrap();
    let undo_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        undo_output.contains("UNDO_ABC\r\n"),
        "one Undo did not restore the complete selection edit:\n{undo_output:?}"
    );

    let mut kill_ring = b"echo KILL_AB\x18\x0b".to_vec();
    kill_ring.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    kill_ring.extend_from_slice(b"11;12~\x19\r");
    pty.write(&kill_ring).unwrap();
    let kill_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        kill_output.contains("KILL_AKEEP\r\n"),
        "selection deletion replaced the user's kill buffer:\n{kill_output:?}"
    );

    let mut prefix = b"XXecho PREFIX".to_vec();
    prefix.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    prefix.extend_from_slice(b"0;2~\r");
    pty.write(&prefix).unwrap();
    let prefix_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        prefix_output.contains("PREFIX\r\n"),
        "a selection touching the start of BUFFER was not removed:\n{prefix_output:?}"
    );

    let mut suffix = b"echo SUFFIXXX".to_vec();
    suffix.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    suffix.extend_from_slice(b"11;13~\r");
    pty.write(&suffix).unwrap();
    let suffix_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        suffix_output.contains("SUFFIX\r\n"),
        "a selection touching the end of BUFFER was not removed:\n{suffix_output:?}"
    );

    let mut cursor = b"echo CUR_ABCDE".to_vec();
    cursor.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    cursor.extend_from_slice(b"10;13~X\r");
    pty.write(&cursor).unwrap();
    let cursor_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        cursor_output.contains("CUR_AXE\r\n"),
        "the caret did not land at the first deleted character:\n{cursor_output:?}"
    );

    let mut whole = b"echo WHOLE_BAD".to_vec();
    whole.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    whole.extend_from_slice(b"0;14~echo WHOLE_OK\r");
    pty.write(&whole).unwrap();
    let whole_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        whole_output.contains("WHOLE_OK\r\n") && !whole_output.contains("WHOLE_BAD\r\n"),
        "deleting the complete BUFFER left old text behind:\n{whole_output:?}"
    );

    // Seed all 1024 characters in one ZLE transaction. Typing them individually would
    // generate a quadratic stream of edit-line reports and make the test exercise PTY
    // backpressure rather than the four-digit range boundary it is meant to isolate.
    let mut longest = b"\x18\x0c".to_vec();
    longest.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    longest.extend_from_slice(b"1000;1024~\r");
    pty.write(&longest).unwrap();
    let longest_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        longest_output.contains("MT_MAX\r\n"),
        "the widget rejected its longest valid four-digit packet:\n{longest_output:?}"
    );

    let mut malformed = b"echo SAFE".to_vec();
    malformed.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    malformed.extend_from_slice(b"0;x~\r");
    pty.write(&malformed).unwrap();
    let malformed_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        malformed_output.contains("SAFE\r\n"),
        "a malformed private payload changed BUFFER:\n{malformed_output:?}"
    );

    for (tag, payload) in [
        ("EMPTY_FIRST", ";1~"),
        ("EMPTY_LAST", "0;~"),
        ("EXTRA_FIELD", "0;1;2~"),
        ("EMPTY_RANGE", "1;1~"),
        ("REVERSED", "2;1~"),
    ] {
        let marker = format!("FIELDS_{tag}");
        let mut invalid = format!("echo {marker}").into_bytes();
        invalid.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
        invalid.extend_from_slice(payload.as_bytes());
        invalid.push(b'\r');
        pty.write(&invalid).unwrap();
        let output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
        assert!(
            output.contains(&format!("{marker}\r\n")),
            "invalid range {payload:?} changed BUFFER:\n{output:?}"
        );
    }

    let mut out_of_range = b"echo RANGE".to_vec();
    out_of_range.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    out_of_range.extend_from_slice(b"0;999~\r");
    pty.write(&out_of_range).unwrap();
    let range_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        range_output.contains("RANGE\r\n"),
        "an out-of-range private payload changed BUFFER:\n{range_output:?}"
    );

    let mut incomplete = b"echo WAIT".to_vec();
    incomplete.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    pty.write(&incomplete).unwrap();
    // Longer than zsh's default 400 ms escape-sequence disambiguation window: the
    // private widget must have observed the truncated packet and returned before X.
    std::thread::sleep(Duration::from_millis(600));
    pty.write(b"X\r").unwrap();
    let timeout_output = read_until(&pty, "WAITX\r\n", Duration::from_secs(10));
    assert!(
        timeout_output.contains("WAITX\r\n"),
        "an incomplete payload swallowed later keyboard input:\n{timeout_output:?}"
    );
}

#[test]
fn private_selection_delete_runs_in_vi_insert_and_command_maps() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some("bindkey -v".to_owned()),
        input_dock: true,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn vi-mode zsh for selection delete");
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

    let mut viins = b"echo VIINS_ABCDE".to_vec();
    viins.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    viins.extend_from_slice(b"12;15~\r");
    pty.write(&viins).unwrap();
    let insert_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        insert_output.contains("VIINS_AE\r\n"),
        "the viins binding did not own the selection edit:\n{insert_output:?}"
    );

    pty.write(b"echo VICMD_ABCDE\x1b").unwrap();
    // Let ZLE resolve the standalone Escape and switch `main` from viins to vicmd before
    // the private sequence arrives; otherwise the test would only exercise viins twice.
    std::thread::sleep(Duration::from_millis(600));
    let mut vicmd = crate::PROMPT_SELECTION_DELETE.to_vec();
    vicmd.extend_from_slice(b"12;15~\r");
    pty.write(&vicmd).unwrap();
    let command_output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        command_output.contains("VICMD_AE\r\n"),
        "the vicmd binding did not own the selection edit:\n{command_output:?}"
    );
}

#[test]
fn private_dock_cursor_moves_once_and_rejects_stale_or_malformed_packets() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some(
            "bindkey -N metalterm-cursor-e2e emacs; bindkey -A metalterm-cursor-e2e main; \
             _mt_user_right() { BUFFER+=Z; }; zle -N _mt_user_right; \
             bindkey -M metalterm-cursor-e2e '^[[C' _mt_user_right; \
             _mt_seed_cursor() { BUFFER='echo MT_MAX'; \
               while (( ${#BUFFER} < 1024 )); do BUFFER+=' '; done; CURSOR=1024; }; \
             zle -N _mt_seed_cursor; bindkey -M metalterm-cursor-e2e '^X^L' _mt_seed_cursor"
                .to_owned(),
        ),
        input_dock: true,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn zsh for dock cursor synchronization");
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

    let mut input = "echo MT_A日本B".as_bytes().to_vec();
    input.extend_from_slice(crate::PROMPT_DOCK_CURSOR);
    input.extend_from_slice(b"12;9~X\r");
    pty.write(&input).unwrap();
    let output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        output.contains("MT_AX日本B\r\n"),
        "absolute cursor positioning counted bytes or ignored the active edge:\n{output:?}"
    );

    // The transport bypasses the user's ordinary Right binding, which remains intact.
    pty.write(b"echo USER_\x1b[C\r").unwrap();
    let ordinary = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(ordinary.contains("USER_Z\r\n"), "{ordinary:?}");

    pty.write(b"\x18\x0c").unwrap();
    let _ = read_until(&pty, "\x1b]7784;buf;1024;", Duration::from_secs(10));
    let mut move_to_start = crate::PROMPT_DOCK_CURSOR.to_vec();
    move_to_start.extend_from_slice(b"1024;0~");
    pty.write(&move_to_start).unwrap();
    let start = read_until(&pty, "\x1b]7784;buf;0;", Duration::from_secs(10));
    assert_eq!(
        start.matches("\x1b]7784;buf;").count(),
        1,
        "crossing a full dock buffer emitted intermediate cursor reports: {start:?}"
    );
    let mut move_to_end = crate::PROMPT_DOCK_CURSOR.to_vec();
    move_to_end.extend_from_slice(b"1024;1024~\r");
    pty.write(&move_to_end).unwrap();
    let end = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(end.contains("MT_MAX\r\n"), "{end:?}");

    for payload in ["8;0~", "9;10~", ";0~", "9;~", "9;x~", "9;0;1~"] {
        let mut invalid = b"echo SAFE".to_vec();
        invalid.extend_from_slice(crate::PROMPT_DOCK_CURSOR);
        invalid.extend_from_slice(payload.as_bytes());
        invalid.extend_from_slice(b"X\r");
        pty.write(&invalid).unwrap();
        let output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
        assert!(
            output.contains("SAFEX\r\n"),
            "rejected cursor packet {payload:?} moved the caret or leaked payload:\n{output:?}"
        );
    }

    let mut incomplete = b"echo WAIT".to_vec();
    incomplete.extend_from_slice(crate::PROMPT_DOCK_CURSOR);
    pty.write(&incomplete).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    pty.write(b"X\r").unwrap();
    let output = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(
        output.contains("WAITX\r\n"),
        "truncated cursor packet blocked ZLE or swallowed the next key:\n{output:?}"
    );
}

#[test]
fn private_dock_cursor_runs_in_vi_insert_and_command_maps() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some("bindkey -v".to_owned()),
        input_dock: true,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn vi-mode zsh for dock cursor synchronization");
    let _ = read_until(&pty, "\x1b]7784;buf;0;;\x07", Duration::from_secs(10));

    let mut viins = b"echo VIINS_AB".to_vec();
    viins.extend_from_slice(crate::PROMPT_DOCK_CURSOR);
    viins.extend_from_slice(b"13;12~X\r");
    pty.write(&viins).unwrap();
    let inserted = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(inserted.contains("VIINS_AXB\r\n"), "{inserted:?}");

    pty.write(b"echo VICMD_AB\x1b").unwrap();
    std::thread::sleep(Duration::from_millis(600));
    let mut vicmd = crate::PROMPT_DOCK_CURSOR.to_vec();
    vicmd.extend_from_slice(b"13;11~iX\r");
    pty.write(&vicmd).unwrap();
    let commanded = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));
    assert!(commanded.contains("VICMD_XAB\r\n"), "{commanded:?}");
}

#[test]
fn private_selection_delete_is_not_installed_without_the_input_dock() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let config = SpawnConfig {
        shell: shell.to_os_string(),
        startup_command: Some(
            "bindkey -N metalterm-dockless-delete emacs; \
             bindkey -A metalterm-dockless-delete main; \
             _mt_user_private() { BUFFER+=X; }; zle -N _mt_user_private; \
             bindkey -M metalterm-dockless-delete '^[[27;9;88~' _mt_user_private; \
             bindkey -M metalterm-dockless-delete '^[[27;9;71~' _mt_user_private"
                .to_owned(),
        ),
        input_dock: false,
    };
    let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
        .expect("could not spawn dockless zsh for the private binding control");
    let _ = read_until(&pty, "\x1b]133;B\x07", Duration::from_secs(10));

    let mut input = b"echo DOCKLESS_".to_vec();
    input.extend_from_slice(crate::PROMPT_SELECTION_DELETE);
    input.extend_from_slice(crate::PROMPT_DOCK_CURSOR);
    input.push(b'\r');
    pty.write(&input).unwrap();
    let output = read_until(&pty, "DOCKLESS_XX\r\n", Duration::from_secs(10));
    assert!(
        output.contains("DOCKLESS_XX\r\n"),
        "dockless integration replaced the user's private key binding:\n{output:?}"
    );
}

#[test]
fn zsh_reports_an_environment_activated_by_a_user_precmd_hook_without_one_prompt_delay() {
    let shell = std::ffi::OsStr::new("/bin/zsh");
    if !Path::new(shell).exists() {
        eprintln!("no /bin/zsh; skipping");
        return;
    }
    let pty =
        Pty::spawn_shell(size(), default_theme(), None, shell, None).expect("could not spawn zsh");
    let _ = read_until(&pty, "\x1b]7786;venv;\x07", Duration::from_secs(10));

    pty.write(
        b"_activate_from_user_precmd() { export VIRTUAL_ENV=/private/tmp/hooked VIRTUAL_ENV_PROMPT=hooked; }; precmd_functions+=(_activate_from_user_precmd)\r",
    )
    .unwrap();
    let report = "\x1b]7786;venv;(hooked)\x07";
    let prompt = read_until(&pty, report, Duration::from_secs(10));
    assert!(
        prompt.contains(report),
        "shell context was sampled before the user's precmd hook:\n{prompt:?}"
    );
}
