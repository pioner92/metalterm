# MetalTerm semantic shell integration. This file is sourced after the user's .zshrc.
if [[ -z ${METALTERM_SHELL_INTEGRATION_ACTIVE-} ]]; then
  typeset -g METALTERM_SHELL_INTEGRATION_ACTIVE=1
  typeset -g _metalterm_command_running=0
  typeset -gr _metalterm_prompt_end=$'%{\e]133;B\a%}'
  # What was last reported, so a redraw that changed nothing writes nothing. zsh redraws
  # for reasons that are not typing — syntax highlighting, an autosuggestion, a keymap
  # change — and each one would otherwise repeat the whole buffer down the pty.
  typeset -g _metalterm_reported=
  # A buffer longer than this is reported truncated. The pinned input is one line, so
  # nothing past it can be shown, and this write happens on every keystroke.
  typeset -gri _metalterm_buffer_max=1024

  _metalterm_precmd_start() {
    local command_status=$?
    if (( _metalterm_command_running )); then
      printf '\e]133;D;%d\a' "$command_status"
      _metalterm_command_running=0
    fi
    printf '\e]133;A\a'
    # OSC 7 keeps the terminal's idea of the working directory current — the status bar's
    # path and the branch it polls git for both hang off this, and without it the bar is
    # blank however well the 133 markers land. bash and fish have always reported it.
    printf '\e]7;file://%s%s\e\\' "${HOST:-localhost}" "$PWD"
  }

  _metalterm_precmd_prompt_end() {
    if [[ $PROMPT == *${_metalterm_prompt_end} ]]; then
      PROMPT=${PROMPT%${_metalterm_prompt_end}}
    fi
    PROMPT+=$_metalterm_prompt_end
  }

  _metalterm_preexec() {
    printf '\e]133;C\a'
    _metalterm_command_running=1
  }

  # Reports the line editor's buffer, which is what the pinned input draws.
  #
  # The terminal used to read the typed text back off the screen, starting from wherever
  # OSC 133's `B` marker said the prompt ended. That marker rides on `PROMPT`, and a theme
  # that rebuilds `PROMPT` in its own precmd — powerlevel10k does, every prompt — drops
  # it; then the boundary is a guess, and a right-hand prompt lands in the input as if the
  # user had typed it. A string off `$BUFFER` has no boundary to guess.
  #
  # See `crates/mt-core/src/editline.rs` for the wire format.
  _metalterm_report_buffer() {
    local text=${BUFFER[1,$_metalterm_buffer_max]}
    integer cursor=$(( CURSOR < _metalterm_buffer_max ? CURSOR : _metalterm_buffer_max ))
    [[ "$cursor;$text" == "$_metalterm_reported" ]] && return
    _metalterm_reported="$cursor;$text"

    # Backslash first: every rule below adds one, and escaping it afterwards would
    # escape those too.
    text=${text//\\/\\\\}
    text=${text//$'\n'/\\n}
    text=${text//$'\r'/\\r}
    text=${text//$'\t'/\\t}
    text=${text//$'\e'/\\e}
    text=${text//$'\a'/\\a}
    # Whatever control characters are left have no name here and would end the sequence
    # early or be dropped by the parser anyway — losing them on this side at least makes
    # it predictable. `;` is last because it is the parameter separator; `\;` would not
    # help, the literal byte would still split it.
    text=${text//[[:cntrl:]]/}
    text=${text//;/\\x3b}
    printf '\e]7784;buf;%d;%s\a' "$cursor" "$text"
  }

  # `accept-line` leaves the buffer behind; nothing else would say it is gone until the
  # next prompt, and the input would hold the command that is already running.
  _metalterm_report_done() {
    _metalterm_reported=
    printf '\e]7784;buf;0;\a'
  }

  # `add-zle-hook-widget` appends to a list the dispatcher walks, so this composes with
  # powerlevel10k and zsh-syntax-highlighting whichever order they load in. Capturing
  # `widgets[zle-line-init]` and rebinding it — what this file used to do — does not: a
  # plugin that binds afterwards simply replaces the binding, which is how the `B` marker
  # came to go missing in the first place.
  if autoload -Uz add-zle-hook-widget 2>/dev/null && (( $+functions[add-zle-hook-widget] )); then
    add-zle-hook-widget line-pre-redraw _metalterm_report_buffer
    add-zle-hook-widget line-init _metalterm_report_buffer
    add-zle-hook-widget line-finish _metalterm_report_done
  else
    # zsh older than 5.3 has no hook list. Chain by hand and accept that a plugin loading
    # after us wins.
    if [[ ${widgets[zle-line-pre-redraw]-} == user:* ]]; then
      typeset -g _metalterm_prev_redraw=${widgets[zle-line-pre-redraw]#user:}
    fi
    _metalterm_zle_line_pre_redraw() {
      _metalterm_report_buffer
      [[ -n ${_metalterm_prev_redraw-} ]] && "$_metalterm_prev_redraw" "$@"
      return 0
    }
    zle -N zle-line-pre-redraw _metalterm_zle_line_pre_redraw
  fi

  # Status capture must run before user hooks; the prompt suffix must run after them.
  precmd_functions=(
    _metalterm_precmd_start
    ${precmd_functions:#_metalterm_precmd_start}
  )
  precmd_functions=(
    ${precmd_functions:#_metalterm_precmd_prompt_end}
    _metalterm_precmd_prompt_end
  )
  preexec_functions=(
    _metalterm_preexec
    ${preexec_functions:#_metalterm_preexec}
  )
fi
