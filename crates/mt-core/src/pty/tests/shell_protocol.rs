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
