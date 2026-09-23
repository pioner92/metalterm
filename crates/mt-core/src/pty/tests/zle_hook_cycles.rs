#![cfg(test)]

//! A highlighter that wraps zsh's hook dispatcher calls it back through an alias. Each
//! repair must keep every hook running exactly once per prompt, never re-queue that
//! wrapper into a cycle, and settle after one reinstall.

use super::*;
use std::collections::HashMap;

/// fast-syntax-highlighting's `_zsh_highlight_bind_widgets` loop, verbatim but for the
/// exclusion pattern (a variable here) and the `zsh/zleparameter` check; `_zsh_highlight`
/// counts the `$WIDGET` it ran under.
const RC: &str = r#"FUNCNEST=20
typeset -gA MT_N MT_HL
MT_EXCLUDE='(.*|run-help|which-command|beep|set-local-history|yank|zle-line-pre-redraw|zle-keymap-select)'
_zsh_highlight() { MT_HL[$WIDGET]=$(( ${MT_HL[$WIDGET]:-0} + 1 )) }
_zsh_highlight_call_widget() { integer ret; builtin zle "$@"; ret=$?; _zsh_highlight; return $ret }
_mt_wrap() {
  setopt localoptions noksharrays
  local -F2 SECONDS
  local prefix=orig-s${SECONDS/./}-r$(( RANDOM % 1000 ))
  local -U widgets_to_bind
  widgets_to_bind=(${${(k)widgets}:#${~MT_EXCLUDE}})
  widgets_to_bind+=(zle-line-finish zle-isearch-update)
  local cur_widget
  for cur_widget in $widgets_to_bind; do
    case ${widgets[$cur_widget]-} in
      user:_zsh_highlight_widget_*);;
      user:*) zle -N -- $prefix-$cur_widget ${widgets[$cur_widget]#*:}
              eval "_zsh_highlight_widget_${(q)prefix}-${(q)cur_widget}() { _zsh_highlight_call_widget ${(q)prefix}-${(q)cur_widget} -- \"\$@\" }"
              zle -N -- $cur_widget _zsh_highlight_widget_$prefix-$cur_widget;;
      completion:*) zle -C $prefix-$cur_widget ${${(s.:.)widgets[$cur_widget]}[2,3]}
              eval "_zsh_highlight_widget_${(q)prefix}-${(q)cur_widget}() { _zsh_highlight_call_widget ${(q)prefix}-${(q)cur_widget} -- \"\$@\" }"
              zle -N -- $cur_widget _zsh_highlight_widget_$prefix-$cur_widget;;
      builtin) eval "_zsh_highlight_widget_${(q)prefix}-${(q)cur_widget}() { _zsh_highlight_call_widget .${(q)cur_widget} -- \"\$@\" }"
               zle -N -- $cur_widget _zsh_highlight_widget_$prefix-$cur_widget;;
      *) if [[ $cur_widget == zle-* ]] && [[ -z ${widgets[$cur_widget]-} ]]; then
           _zsh_highlight_widget_${cur_widget}() { :; _zsh_highlight }
           zle -N -- $cur_widget _zsh_highlight_widget_$cur_widget
         fi;;
    esac
  done
}
_mt_ui() { MT_N[ui]=$(( ${MT_N[ui]:-0} + 1 )) }
_mt_uf() { MT_N[uf]=$(( ${MT_N[uf]:-0} + 1 )) }
_mt_xi() { MT_N[xi]=$(( ${MT_N[xi]:-0} + 1 )) }
_mt_xf() { MT_N[xf]=$(( ${MT_N[xf]:-0} + 1 )) }
_mt_counts() {
  print -r -- "MT_${(U):-counts} ui=${MT_N[ui]:-0} uf=${MT_N[uf]:-0} ours=${MT_N[ours]:-0} hi=${MT_HL[zle-line-init]:-0} hf=${MT_HL[zle-line-finish]:-0} xi=${MT_N[xi]:-0} xf=${MT_N[xf]:-0} inst=${MT_N[inst]:-0} END"
  local inst=${MT_N[inst]:-0}
  MT_N=(inst $inst)
  MT_HL=()
}
precmd_functions+=(_mt_counts)
"#;

/// The user's hooks as the dispatcher holds them before any highlighter loads.
const AZHW_HOOKS: &str = "autoload -Uz add-zle-hook-widget\n\
    add-zle-hook-widget line-init _mt_ui\n\
    add-zle-hook-widget line-finish _mt_uf\n";

/// Counts reinstalls and our line-init report; evaluated after the integration's setup.
const SHIMS: &str = "functions[_mt_real_install]=$functions[_metalterm_install_zle_hooks]; \
    _metalterm_install_zle_hooks() { MT_N[inst]=$(( ${MT_N[inst]:-0} + 1 )); _mt_real_install \"$@\" }; \
    functions[_mt_real_report]=$functions[_metalterm_report_line_init]; \
    _metalterm_report_line_init() { MT_N[ours]=$(( ${MT_N[ours]:-0} + 1 )); _mt_real_report \"$@\" }";

const IDLE: &str = "\x1b]7784;buf;0;";

struct Shell {
    pty: Pty,
    home: PathBuf,
    out: String,
}

impl Shell {
    fn spawn(label: &str, rc_extra: &str) -> Option<Self> {
        let shell = std::ffi::OsStr::new("/bin/zsh");
        if !Path::new(shell).exists() {
            eprintln!("no /bin/zsh shell; skipping");
            return None;
        }
        let home = scratch_dir(label);
        fs::write(home.join(".zshrc"), format!("{RC}{rc_extra}")).unwrap();
        let config = SpawnConfig {
            shell: shell.to_os_string(),
            startup_command: Some(SHIMS.to_owned()),
            input_dock: true,
        };
        TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = Some(home.clone()));
        let pty = Pty::spawn_shell_with_config(size(), default_theme(), None, &config, None)
            .expect("could not spawn zsh");
        TEST_USER_ZDOTDIR.with(|dir| *dir.borrow_mut() = None);
        let out = read_until(&pty, IDLE, Duration::from_secs(5));
        Some(Self { pty, home, out })
    }

    /// Runs `command` and returns the counts for the prompt it was typed at.
    fn run(&mut self, command: &str) -> HashMap<String, u32> {
        self.pty.write(format!("{command}\r").as_bytes()).unwrap();
        let mut chunk = read_until(&self.pty, " END", Duration::from_secs(5));
        if chunk
            .rfind("MT_COUNTS ")
            .is_some_and(|at| !chunk[at..].contains(IDLE))
        {
            chunk.push_str(&read_until(&self.pty, IDLE, Duration::from_secs(5)));
        }
        self.out.push_str(&chunk);
        let counts = chunk
            .rfind("MT_COUNTS ")
            .map(|at| &chunk[at + "MT_COUNTS ".len()..])
            .and_then(|line| line.split(" END").next())
            .unwrap_or_else(|| panic!("`{command}` printed no counts:\n{:?}", self.out));
        counts
            .split_whitespace()
            .filter_map(|pair| pair.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.parse().unwrap()))
            .collect()
    }

    /// Three settled prompts: every hook exactly once, and no reinstall among them.
    fn assert_settled(&mut self, expect: &[(&str, u32)]) {
        let mut installs = None;
        for _ in 0..3 {
            let counts = self.run("true");
            for &(key, want) in expect {
                assert_eq!(
                    counts[key], want,
                    "hook `{key}` ran {} times in one prompt, want {want}: {counts:?}\n{:?}",
                    counts[key], self.out
                );
            }
            let inst = counts["inst"];
            assert_eq!(
                *installs.get_or_insert(inst),
                inst,
                "the hooks were reinstalled on a settled prompt:\n{:?}",
                self.out
            );
        }
        self.assert_no_recursion();
    }

    fn assert_no_recursion(&self) {
        assert!(
            !self.out.contains("maximum nested function level")
                && !self.out.contains("recursion limit"),
            "a line-editor hook recursed:\n{:?}",
            self.out
        );
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

const ALL_ONCE: &[(&str, u32)] = &[("ui", 1), ("uf", 1), ("ours", 1), ("hi", 1), ("hf", 1)];

/// The reported bug: a deferred (zinit turbo) fast-syntax-highlighting wraps the dispatcher,
/// and the next repair queued that wrapper inside the dispatcher it calls.
#[test]
fn a_deferred_highlighter_wrapping_the_dispatcher_runs_every_hook_once() {
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-deferred", AZHW_HOOKS) else {
        return;
    };
    let before = shell.run("true");
    assert_eq!((before["ui"], before["ours"], before["hi"]), (1, 1, 0));
    shell.run("_mt_wrap");
    shell.assert_settled(ALL_ONCE);
}

/// Loaded eagerly from `.zshrc`, the highlighter has already wrapped the dispatcher when
/// the first install runs.
#[test]
fn a_highlighter_loaded_before_the_integration_runs_every_hook_once() {
    let rc = format!("{AZHW_HOOKS}_mt_wrap\n");
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-eager", &rc) else {
        return;
    };
    shell.assert_settled(ALL_ONCE);
}

/// `source ~/.zshrc` wraps a second time around the repaired dispatcher. Both wrappers
/// highlight; every real hook still runs once.
#[test]
fn a_re_sourced_highlighter_stacks_without_duplicating_hooks() {
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-stacked", AZHW_HOOKS) else {
        return;
    };
    shell.run("_mt_wrap");
    shell.run("true");
    shell.run("_mt_wrap");
    shell.run("true");
    for _ in 0..3 {
        let counts = shell.run("true");
        assert_eq!(
            (counts["ui"], counts["uf"], counts["ours"]),
            (1, 1, 1),
            "{counts:?}"
        );
        assert!(
            counts["hi"] >= 1 && counts["hf"] >= 1,
            "a wrapper was lost: {counts:?}"
        );
    }
    shell.assert_no_recursion();
}

/// z-sy-h 0.7 highlights only when the wrapped widget succeeds, and also wraps
/// `zle-line-pre-redraw`: the cut alias must return 0 on all three hooks.
#[test]
fn a_status_sensitive_highlighter_still_highlights_after_the_repair() {
    let rc = format!(
        "{AZHW_HOOKS}_zsh_highlight_call_widget() {{ builtin zle \"$@\" && _zsh_highlight }}\n\
         MT_EXCLUDE='(.*|run-help|which-command|beep|set-local-history|yank)'\n"
    );
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-zsyh", &rc) else {
        return;
    };
    shell.run("_mt_wrap");
    shell.assert_settled(ALL_ONCE);
}

/// Wrapped and then re-dispatched by a third plugin in the same command: every hook name is
/// back where it was, so only the hook lists reveal the queued wrapper.
#[test]
fn a_wrap_hidden_behind_a_later_hook_registration_is_still_repaired() {
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-hidden", AZHW_HOOKS) else {
        return;
    };
    shell.run(
        "_mt_wrap; add-zle-hook-widget line-init _mt_xi; add-zle-hook-widget line-finish _mt_xf",
    );
    let mut expect = ALL_ONCE.to_vec();
    expect.extend([("xi", 1), ("xf", 1)]);
    shell.assert_settled(&expect);
}

/// A widget that does not call back (oh-my-zsh's legacy `echoti smkx`) replacing the
/// repaired dispatcher is preserved, and the wrapper queued with a cut alias still runs once.
#[test]
fn a_foreign_line_init_after_the_repair_is_preserved_and_runs_once() {
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-foreign", AZHW_HOOKS) else {
        return;
    };
    shell.run("_mt_wrap");
    shell.run("true");
    shell.run("zle -N zle-line-init _mt_xi");
    let mut expect = ALL_ONCE.to_vec();
    expect.push(("xi", 1));
    shell.assert_settled(&expect);
}

const FALLBACK_HOOKS: &str = "typeset -ga MT_SAVED_FPATH=(\"${fpath[@]}\")\n\
    fpath=(/definitely/missing)\n\
    zle -N zle-line-init _mt_ui\n\
    zle -N zle-line-finish _mt_uf\n";

/// Without `add-zle-hook-widget`, our direct wrapper is what the highlighter aliases; the
/// user widget the wrapper called must survive the cut.
#[test]
fn the_direct_fallback_survives_a_highlighter_wrapping_it() {
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-fallback", FALLBACK_HOOKS) else {
        return;
    };
    let before = shell.run("true");
    assert_eq!((before["ui"], before["ours"]), (1, 1), "{before:?}");
    shell.run("_mt_wrap");
    shell.assert_settled(ALL_ONCE);
}

#[test]
fn the_direct_fallback_survives_a_re_sourced_highlighter() {
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-fallback-stacked", FALLBACK_HOOKS) else {
        return;
    };
    shell.run("_mt_wrap");
    shell.run("true");
    shell.run("_mt_wrap");
    shell.run("true");
    for _ in 0..3 {
        let counts = shell.run("true");
        assert_eq!(
            (counts["ui"], counts["uf"], counts["ours"]),
            (1, 1, 1),
            "{counts:?}"
        );
        assert!(
            counts["hi"] >= 1 && counts["hf"] >= 1,
            "a wrapper was lost: {counts:?}"
        );
    }
    shell.assert_no_recursion();
}

/// The fallback, wrapped, then migrated when a late plugin brings the dispatcher: the user
/// widget is registered directly, so the cut alias must not run it a second time.
#[test]
fn a_wrapped_fallback_migrates_to_a_late_dispatcher_with_every_hook_once() {
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-fallback-migrate", FALLBACK_HOOKS) else {
        return;
    };
    shell.run("_mt_wrap");
    shell.run("true");
    shell.run(
        "fpath=(\"${MT_SAVED_FPATH[@]}\"); autoload -Uz +X add-zle-hook-widget; \
         add-zle-hook-widget line-init _mt_xi; add-zle-hook-widget line-finish _mt_xf",
    );
    let mut expect = ALL_ONCE.to_vec();
    expect.extend([("xi", 1), ("xf", 1)]);
    shell.assert_settled(&expect);
}

/// `zle -D` with the next command already typed leaves a deleted widget that a value scan
/// of `$widgets` dereferences: zsh 5.9 segfaults. The queued wrapper forces the walk to run.
#[test]
fn removing_the_hooks_with_typeahead_pending_leaves_the_shell_alive() {
    let rc = format!("{AZHW_HOOKS}_mt_wrap\n");
    let Some(mut shell) = Shell::spawn("zsh-zle-cycle-typeahead", &rc) else {
        return;
    };
    for _ in 0..3 {
        shell
            .pty
            .write(
                b"zle -D zle-line-init zle-line-finish zle-line-pre-redraw\r\
                  echo MT_AL${:-IVE}\r",
            )
            .unwrap();
        let out = read_until(&shell.pty, "MT_ALIVE\r\n", Duration::from_secs(5));
        shell.out.push_str(&out);
        assert!(
            out.contains("MT_ALIVE\r\n"),
            "the shell died:\n{:?}",
            shell.out
        );
    }
    let _ = read_until(&shell.pty, IDLE, Duration::from_secs(5));
    shell.assert_settled(ALL_ONCE);
}

/// The repair and the per-prompt signature run under the user's global options.
#[test]
fn the_repair_holds_under_err_return_and_warn_create_global() {
    // After the hooks: stock `add-zle-hook-widget` itself aborts under `err_return`.
    for (label, hooks) in [
        ("zsh-zle-cycle-options", AZHW_HOOKS),
        ("zsh-zle-cycle-options-fallback", FALLBACK_HOOKS),
    ] {
        let rc = format!("{hooks}setopt err_return warn_create_global\n");
        let Some(mut shell) = Shell::spawn(label, &rc) else {
            return;
        };
        shell.run("_mt_wrap");
        shell.assert_settled(ALL_ONCE);
        // An aborted precmd would drop the status mark of each settled prompt.
        assert!(
            shell.out.matches("\x1b]133;D;0").count() >= 4,
            "precmd stopped short under err_return:\n{:?}",
            shell.out
        );
    }
}
