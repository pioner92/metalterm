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

  # SHELL_COLORS.md: the shell palette is derived from the same eight roles as chrome.
  # The app exports `#rrggbb` values, which zsh-syntax-highlighting accepts directly;
  # GNU LS_COLORS needs the equivalent SGR components.
  _metalterm_rgb_triplet() {
    local hex=${1#\#}
    printf '%d;%d;%d' \
      $(( 16#${hex[1,2]} )) $(( 16#${hex[3,4]} )) $(( 16#${hex[5,6]} ))
  }

  _metalterm_rgb_sgr() { printf '38;2;%s' "$(_metalterm_rgb_triplet "$1")"; }
  _metalterm_bg_sgr() { printf '48;2;%s' "$(_metalterm_rgb_triplet "$1")"; }

  _metalterm_apply_shell_colors() {
    [[ ${MT_MANAGE_SHELL_COLORS:-1} == 0 ]] && return 0

    typeset -gA ZSH_HIGHLIGHT_STYLES
    ZSH_HIGHLIGHT_STYLES[default]="fg=$MT_F"
    ZSH_HIGHLIGHT_STYLES[command]="fg=$MT_OK"
    ZSH_HIGHLIGHT_STYLES[builtin]="fg=$MT_OK"
    ZSH_HIGHLIGHT_STYLES[function]="fg=$MT_OK"
    ZSH_HIGHLIGHT_STYLES[alias]="fg=$MT_OK"
    ZSH_HIGHLIGHT_STYLES[hashed-command]="fg=$MT_OK"
    ZSH_HIGHLIGHT_STYLES[unknown-token]="fg=$MT_B"
    ZSH_HIGHLIGHT_STYLES[command-not-found]="fg=$MT_B"
    ZSH_HIGHLIGHT_STYLES[precommand]="fg=$MT_B,bold"
    ZSH_HIGHLIGHT_STYLES[reserved-word]="fg=$MT_A"
    ZSH_HIGHLIGHT_STYLES[path]="fg=$MT_L"
    ZSH_HIGHLIGHT_STYLES[path_pathseparator]="fg=$MT_SHELL_L55"
    ZSH_HIGHLIGHT_STYLES[path_prefix]="fg=$MT_SHELL_L60,underline"
    ZSH_HIGHLIGHT_STYLES[globbing]="fg=$MT_W"
    ZSH_HIGHLIGHT_STYLES[single-quoted-argument]="fg=$MT_SHELL_W85"
    ZSH_HIGHLIGHT_STYLES[double-quoted-argument]="fg=$MT_SHELL_W85"
    ZSH_HIGHLIGHT_STYLES[dollar-quoted-argument]="fg=$MT_SHELL_W85"
    ZSH_HIGHLIGHT_STYLES[single-quoted-argument-unclosed]="fg=$MT_B,underline"
    ZSH_HIGHLIGHT_STYLES[double-quoted-argument-unclosed]="fg=$MT_B,underline"
    ZSH_HIGHLIGHT_STYLES[dollar-quoted-argument-unclosed]="fg=$MT_B,underline"
    ZSH_HIGHLIGHT_STYLES[dollar-double-quoted-argument]="fg=$MT_L"
    ZSH_HIGHLIGHT_STYLES[back-double-quoted-argument]="fg=$MT_L"
    ZSH_HIGHLIGHT_STYLES[command-substitution-delimiter]="fg=$MT_A"
    ZSH_HIGHLIGHT_STYLES[process-substitution-delimiter]="fg=$MT_A"
    ZSH_HIGHLIGHT_STYLES[back-quoted-argument-delimiter]="fg=$MT_A"
    ZSH_HIGHLIGHT_STYLES[single-hyphen-option]="fg=$MT_SHELL_F72"
    ZSH_HIGHLIGHT_STYLES[double-hyphen-option]="fg=$MT_SHELL_F72"
    ZSH_HIGHLIGHT_STYLES[redirection]="fg=$MT_D"
    ZSH_HIGHLIGHT_STYLES[commandseparator]="fg=$MT_D"
    ZSH_HIGHLIGHT_STYLES[named-fd]="fg=$MT_D"
    ZSH_HIGHLIGHT_STYLES[arithmetic-expansion]="fg=$MT_D"
    ZSH_HIGHLIGHT_STYLES[assign]="fg=$MT_F"
    ZSH_HIGHLIGHT_STYLES[history-expansion]="fg=$MT_A"
    ZSH_HIGHLIGHT_STYLES[comment]="fg=$MT_SHELL_D80,italic"
    ZSH_HIGHLIGHT_STYLES[bracket-level-1]="fg=$MT_A"
    ZSH_HIGHLIGHT_STYLES[bracket-level-2]="fg=$MT_L"
    ZSH_HIGHLIGHT_STYLES[bracket-level-3]="fg=$MT_W"
    ZSH_HIGHLIGHT_STYLES[bracket-level-4]="fg=$MT_OK"
    ZSH_HIGHLIGHT_STYLES[bracket-level-5]="fg=$MT_D"
    ZSH_HIGHLIGHT_STYLES[cursor-matchingbracket]="fg=$MT_A,bg=$MT_SHELL_A14,bold"
    ZSH_AUTOSUGGEST_HIGHLIGHT_STYLE="fg=$MT_SHELL_D62"

    local l=$(_metalterm_rgb_sgr "$MT_L")
    local a=$(_metalterm_rgb_sgr "$MT_A")
    local b=$(_metalterm_rgb_sgr "$MT_B")
    local w=$(_metalterm_rgb_sgr "$MT_W")
    local ok=$(_metalterm_rgb_sgr "$MT_OK")
    local d=$(_metalterm_rgb_sgr "$MT_D")
    local media=$(_metalterm_rgb_sgr "$MT_SHELL_A75")
    local build=$(_metalterm_rgb_sgr "$MT_SHELL_D70")
    local special=$(_metalterm_rgb_sgr "$MT_SHELL_W80")
    local privilege_bg=$(_metalterm_bg_sgr "$MT_SHELL_B18")
    export CLICOLOR=1
    export LSCOLORS='GxFxCxDxBxegedabagaced'
    export LS_COLORS="di=${l};1:ln=${a}:or=${b}:mi=${b}:ex=${ok}:so=${special}:pi=${special}:bd=${special}:cd=${special}:su=${b};${privilege_bg}:sg=${b};${privilege_bg}:tw=${b};${privilege_bg}:ow=${b};${privilege_bg}:st=${b};${privilege_bg}:*.zip=${w}:*.tar=${w}:*.gz=${w}:*.zst=${w}:*.xz=${w}:*.7z=${w}:*.png=${media}:*.jpg=${media}:*.jpeg=${media}:*.gif=${media}:*.webp=${media}:*.mp4=${media}:*.mov=${media}:*.mp3=${media}:*.wav=${media}:*.toml=${d}:*.yaml=${d}:*.yml=${d}:*.json=${d}:*.ini=${d}:.*=${d}:*.lock=${build}"
    if [[ -z ${_metalterm_fzf_base_set+x} ]]; then
      typeset -g _metalterm_fzf_base=${FZF_DEFAULT_OPTS:-}
      typeset -g _metalterm_fzf_base_set=1
    fi
    export FZF_DEFAULT_OPTS="${_metalterm_fzf_base:+$_metalterm_fzf_base }--color=fg:$MT_F,bg:-1,hl:$MT_A,fg+:$MT_F,bg+:$MT_SHELL_A12,hl+:$MT_A,info:$MT_D,prompt:$MT_A,pointer:$MT_A,marker:$MT_OK,spinner:$MT_W,header:$MT_D"
  }

  # The parent cannot mutate a running shell's environment. It atomically replaces this
  # tiny file on a live theme switch; command-boundary reads keep the hot ZLE redraw path
  # free of stat calls and guarantee the next launched program inherits the new palette.
  _metalterm_reload_theme() {
    [[ -r ${METALTERM_THEME_FILE:-} ]] || return 0
    local previous=$MT_THEME
    source "$METALTERM_THEME_FILE"
    [[ $MT_THEME == $previous ]] || _metalterm_apply_shell_colors
  }

  _metalterm_precmd_start() {
    local command_status=$?
    _metalterm_reload_theme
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
    _metalterm_reload_theme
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
