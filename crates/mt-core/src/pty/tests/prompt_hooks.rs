#![cfg(test)]

use super::*;

fn zsh() -> bool {
    std::env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        == Some(std::ffi::OsStr::new("zsh"))
}

const PROMPT_A: &str = "\x1b]133;A";
/// Built at runtime by the shell, so zle's echo of the typed line never matches.
const LATE: &str = "MT_LATE_HOOK";
const LATE_HOOK_DEF: &str = "_mt_late() { print -r -- MT_LATE_${(U):-hook} }";

/// The hook's output relative to the next `A` in `out`, from `from` on.
fn late_output_precedes_prompt(out: &str, from: &str) -> bool {
    let Some(start) = out.find(from) else {
        return false;
    };
    let tail = &out[start..];
    match (tail.find(LATE), tail.find(PROMPT_A)) {
        (Some(late), Some(a)) => late < a,
        _ => false,
    }
}

const IDLE: &str = "\x1b]7784;buf;0;";

/// Everything from `marker`'s output through the next empty-buffer report — the prompt
/// that follows the command which printed it.
fn read_prompt_after(pty: &Pty, marker: &str) -> String {
    let mut out = read_until(pty, marker, Duration::from_secs(10));
    let start = out.find(marker).unwrap_or(out.len());
    if !out[start..].contains(IDLE) {
        out.push_str(&read_until(pty, IDLE, Duration::from_secs(10)));
    }
    out[start..].to_owned()
}

fn spawn_at_prompt() -> Pty {
    let pty = Pty::spawn(size()).expect("could not spawn zsh");
    pty.write(b"echo MT_REA${:-DY}\n").unwrap();
    let _ = read_prompt_after(&pty, "MT_READY");
    pty
}

/// `source ~/.zshrc` re-runs `prompt pure`, whose precmd lands after ours and prints the
/// blank row under `A`; the dock then hides it as prompt. Must hold on the very first prompt.
#[test]
fn a_precmd_hook_added_by_a_command_prints_before_that_prompts_marker() {
    if !zsh() {
        return;
    }
    let pty = spawn_at_prompt();
    pty.write(
        format!("{LATE_HOOK_DEF}; precmd_functions+=(_mt_late); echo MT_ARM${{:-ED}}\n")
            .as_bytes(),
    )
    .unwrap();
    let out = read_prompt_after(&pty, "MT_ARMED");
    assert!(
        late_output_precedes_prompt(&out, "MT_ARMED"),
        "a hook appended by the last command printed after OSC 133;A:\n{out:?}"
    );

    pty.write(b"echo MT_FAL${:-SE}; false\n").unwrap();
    let out = read_prompt_after(&pty, "MT_FALSE");
    assert!(
        out.contains("\x1b]133;D;1\x07"),
        "reordering the hooks lost the command's exit status:\n{out:?}"
    );
}

/// A user-owned `precmd` function is theirs: it keeps running, and the order still heals
/// from the next prompt through `_metalterm_precmd_start`.
#[test]
fn a_user_precmd_function_is_kept_and_the_hook_order_heals_next_prompt() {
    if !zsh() {
        return;
    }
    let pty = spawn_at_prompt();
    pty.write(
        format!(
            "precmd() {{ print -r -- MT_USER_${{(U):-precmd}} }}; {LATE_HOOK_DEF}; \
             precmd_functions+=(_mt_late); echo MT_ARM${{:-ED}}\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let _ = read_prompt_after(&pty, "MT_ARMED");

    pty.write(b"echo MT_SECO${:-ND}\n").unwrap();
    let out = read_prompt_after(&pty, "MT_SECOND");
    assert!(
        out.contains("MT_USER_PRECMD"),
        "the user's precmd function was replaced:\n{out:?}"
    );
    assert!(
        late_output_precedes_prompt(&out, "MT_SECOND"),
        "the hook order did not heal by the next prompt:\n{out:?}"
    );
}

/// The hook list as zsh holds it after the prompt that follows `setup`.
fn hook_order_after(pty: &Pty, setup: &str) -> String {
    pty.write(format!("{setup}; echo MT_ARM${{:-ED}}\n").as_bytes())
        .unwrap();
    let _ = read_prompt_after(pty, "MT_ARMED");
    pty.write(b"print -r -- MT_ORD${:-ER}:${(j:,:)precmd_functions[@]}:END\n")
        .unwrap();
    let out = read_until(pty, ":END\r", Duration::from_secs(10));
    let start = out.rfind("MT_ORDER:").expect("no hook list printed") + "MT_ORDER:".len();
    let end = start + out[start..].find(":END").unwrap();
    out[start..end].to_owned()
}

/// Ours bracket the list; everything else keeps its relative order and duplicates of ours
/// collapse, whatever order they arrived in.
#[test]
fn user_hooks_keep_their_order_between_ours_and_ours_are_never_duplicated() {
    if !zsh() {
        return;
    }
    let pty = spawn_at_prompt();
    let order = hook_order_after(
        &pty,
        "_mt_a() { :; }; _mt_b() { :; }; precmd_functions=(_mt_a \
         _metalterm_precmd_prompt_end $precmd_functions _mt_b _metalterm_precmd_start)",
    );
    assert_eq!(
        order,
        "_metalterm_precmd_start,_mt_a,_mt_b,_metalterm_precmd_prompt_end"
    );
}

/// A re-sourced config that assigns the list wholesale used to drop OSC 133 for the rest
/// of the session; the integration must come back on that very prompt.
#[test]
fn the_integration_hooks_survive_a_wholesale_reset_of_the_hook_list() {
    if !zsh() {
        return;
    }
    let pty = spawn_at_prompt();
    pty.write(
        format!("{LATE_HOOK_DEF}; precmd_functions=(_mt_late); echo MT_ARM${{:-ED}}; false\n")
            .as_bytes(),
    )
    .unwrap();
    let out = read_prompt_after(&pty, "MT_ARMED");
    assert!(
        out.contains("\x1b]133;D;1\x07"),
        "the reset lost the command's completion:\n{out:?}"
    );
    assert!(
        late_output_precedes_prompt(&out, "MT_ARMED"),
        "the reset list printed after OSC 133;A:\n{out:?}"
    );
}

/// `source ~/.zshrc` re-adds a theme whose precmd assigns `PROMPT`. Ours must still run
/// after it, or the theme's prompt paints into the grid beside the dock.
#[test]
fn a_theme_precmd_added_after_startup_does_not_take_the_prompt_back() {
    if !zsh() {
        return;
    }
    let pty = spawn_at_prompt();
    pty.write(
        b"_mt_theme() { PROMPT=\"MT_THEME_${(U):-prompt}> \" }; precmd_functions+=(_mt_theme); \
          echo MT_ARM${:-ED}\n",
    )
    .unwrap();
    let out = read_prompt_after(&pty, "MT_ARMED");
    assert!(
        !out.contains("MT_THEME_PROMPT>"),
        "a late theme precmd replaced the dock prompt:\n{out:?}"
    );
}

/// `ksh_arrays` renumbers subscripts from zero; the order check must not misread it.
#[test]
fn the_hook_order_holds_under_ksh_arrays() {
    if !zsh() {
        return;
    }
    let pty = spawn_at_prompt();
    pty.write(
        format!(
            "setopt ksh_arrays; {LATE_HOOK_DEF}; precmd_functions+=(_mt_late); \
             echo MT_ARM${{:-ED}}\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let out = read_prompt_after(&pty, "MT_ARMED");
    assert!(
        late_output_precedes_prompt(&out, "MT_ARMED"),
        "under ksh_arrays a late hook printed after OSC 133;A:\n{out:?}"
    );
    let order = hook_order_after(&pty, "true");
    assert_eq!(
        order,
        "_metalterm_precmd_start,_mt_late,_metalterm_precmd_prompt_end"
    );
}
