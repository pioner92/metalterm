# MetalTerm semantic shell integration. Sourced from a wrapper rcfile after the user's own.
if [ -z "${METALTERM_SHELL_INTEGRATION_ACTIVE-}" ]; then
  METALTERM_SHELL_INTEGRATION_ACTIVE=1

  # OpenSSH forwards TERM with every requested pty, but it cannot forward the local
  # ~/.terminfo entry that makes xterm-metalterm resolvable. Use the standard base entry
  # for remote sessions so a clean server can start ncurses tools at all. Local programs
  # keep the exact MetalTerm entry, and an existing user alias/function keeps precedence.
  if ! alias ssh >/dev/null 2>&1 \
    && ! declare -F ssh >/dev/null 2>&1 \
    && command -v ssh >/dev/null 2>&1; then
    function ssh {
      case ${TERM-} in
        xterm-metalterm|metalterm) TERM=xterm-256color command ssh "$@" ;;
        *) command ssh "$@" ;;
      esac
    }
  fi

  # D (exit status) and A (prompt start) both belong to the moment before the prompt is
  # drawn, and PROMPT_COMMAND is the only hook bash gives for that. The status has to be
  # read on the very first line or anything else in the function clobbers it.
  #
  # D is emitted unconditionally rather than only after a command. The obvious guard — a
  # flag set by the PS0 hook — cannot work: PS0's command substitution runs in a
  # **subshell**, so the assignment is thrown away with it, and D then never fires at
  # all. That was the first version, and it failed against a real bash. D therefore stays
  # unconditional; the terminal accepts it as a completion only for a block that has
  # crossed C, so startup and an empty Enter remain harmless protocol noise.
  _metalterm_precmd() {
    local command_status=$?
    printf '\033]133;D;%d\a' "$command_status"
    printf '\033]133;A;cl=line;mt=click-v1\a'
    _metalterm_at_prompt=1
    # OSC 7 keeps the terminal's idea of the working directory current.
    printf '\033]7;file://%s%s\033\\' "${HOSTNAME:-localhost}" "$PWD"
  }

  # C (command start). PS0 would be the natural hook and cannot be used: it arrived in
  # bash 4.4 and macOS ships 3.2.57, where it is an ordinary unused variable. Its command
  # substitution also runs in a subshell, so it could never have carried the state below.
  #
  # The DEBUG trap runs in the *current* shell, so `_metalterm_at_prompt` sticks. It fires
  # once per command rather than once per line, hence the latch: only the first command
  # after a prompt is the start of a command.
  _metalterm_debug() {
    [ -n "$COMP_LINE" ] && return                  # completion, not a command
    [ "$BASH_COMMAND" = "$PROMPT_COMMAND" ] && return
    if [ "$_metalterm_at_prompt" = 1 ]; then
      _metalterm_at_prompt=0
      printf '\033]133;C\a'
    fi
  }

  case "$PROMPT_COMMAND" in
    *_metalterm_precmd*) ;;
    '') PROMPT_COMMAND=_metalterm_precmd ;;
    *) PROMPT_COMMAND="_metalterm_precmd;$PROMPT_COMMAND" ;;
  esac

  # B marks the end of the prompt, so the terminal knows where typed input begins.
  case "$PS1" in
    *'133;B'*) ;;
    *) PS1="$PS1\[\033]133;B\a\]" ;;
  esac
  trap '_metalterm_debug' DEBUG
  # `bind` without `-m` touches only Readline's current keymap. A user whose rc selected
  # vi mode would therefore get the private click keys in vi-insert but not vi-command;
  # selecting vi later through shell.startup_command left both vi maps untouched. Install
  # the two side-effect-free movements explicitly in every standard editing root.
  for _metalterm_keymap in emacs-standard vi-insert vi-command; do
    bind -m "$_metalterm_keymap" '"\e[27;9;68~": backward-char' 2>/dev/null || true
    bind -m "$_metalterm_keymap" '"\e[27;9;67~": forward-char' 2>/dev/null || true
  done
  unset _metalterm_keymap
fi
