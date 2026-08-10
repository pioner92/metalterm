# MetalTerm semantic shell integration. This file is sourced after the user's .zshrc.
if [[ -z ${METALTERM_SHELL_INTEGRATION_ACTIVE-} ]]; then
  typeset -g METALTERM_SHELL_INTEGRATION_ACTIVE=1
  typeset -g _metalterm_command_running=0
  typeset -gr _metalterm_prompt_end=$'%{\e]133;B\a%}'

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
