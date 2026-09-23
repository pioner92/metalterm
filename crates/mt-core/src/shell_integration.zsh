# MetalTerm semantic shell integration. This file is sourced after the user's .zshrc.
#
# Aliases are turned off for the length of this file, and put back at the end. zsh expands
# an alias when it *parses* the name, so with `alias ls=eza` — which oh-my-zsh and most
# hand-written configs set — the `ls()` definition below is a syntax error, and a syntax
# error takes the rest of the file with it: no `_metalterm_setup_line_editor`, no OSC 133,
# no pinned input. Measured against a real config, where it cost every function after
# line 74.
#
# This has to sit outside the `if` block, not inside it: zsh parses a compound command
# whole before it runs any of it, so a `setopt` in there would run long after the
# definitions it was meant to protect had already been parsed.
if [[ -o aliases ]]; then
  _metalterm_restore_aliases=1
else
  _metalterm_restore_aliases=0
fi
setopt no_aliases
if [[ -z ${_metalterm_input_dock_mode+x} ]]; then
  typeset -gr _metalterm_input_dock_mode=${METALTERM_INPUT_DOCK:-1}
fi
unset METALTERM_INPUT_DOCK
if [[ -z ${METALTERM_SHELL_INTEGRATION_ACTIVE-} ]]; then
  typeset -g METALTERM_SHELL_INTEGRATION_ACTIVE=1
  typeset -g _metalterm_command_running=0
  typeset -gr _metalterm_prompt_end=$'%{\e]133;B\a%}'

  # OpenSSH forwards TERM with every requested pty, but it cannot forward the local
  # ~/.terminfo entry that makes xterm-metalterm resolvable. Use the standard base entry
  # for remote sessions so a clean server can start ncurses tools at all. Local programs
  # keep the exact MetalTerm entry, and an existing user alias/function keeps precedence.
  if (( ! $+aliases[ssh] && ! $+functions[ssh] && $+commands[ssh] )); then
    ssh() {
      case ${TERM-} in
        xterm-metalterm|metalterm) TERM=xterm-256color command ssh "$@" ;;
        *) command ssh "$@" ;;
      esac
    }
  fi

  # What was last reported, so a redraw that changed nothing writes nothing. zsh redraws
  # for reasons that are not typing — syntax highlighting, an autosuggestion, a keymap
  # change — and each one would otherwise repeat the whole buffer down the pty.
  typeset -gi _metalterm_reported_cursor=-1
  typeset -g _metalterm_reported_buffer=
  typeset -g _metalterm_reported_suggestion=
  typeset -gi _metalterm_reported_plain=0
  typeset -g _metalterm_reported_virtual_env=
  typeset -gi _metalterm_virtual_env_reported=0
  # Beyond this size the real terminal grid keeps ownership. Publishing a truncated
  # prefix would make the visible command disagree with what Enter submits.
  typeset -gri _metalterm_buffer_max=1024
  typeset -gri _metalterm_suggestion_max=512
  typeset -gi _metalterm_owns_suggestion=0
  typeset -g _metalterm_suggested_for=
  typeset -g _metalterm_suggested_suffix=
  typeset -gri _metalterm_history_max=256
  typeset -ga _metalterm_history_recent=()

  # zsh's `PROMPT_SP` repair paints `PROMPT_EOL_MARK` (a literal `%` by default) when a
  # startup file writes without a trailing newline. That transient glyph can reach the
  # terminal's scrollback before zsh erases its prompt row. Keep only startup prompts
  # marker-free; line-init restores the user's exact value before editing begins.
  typeset -gi _metalterm_restore_prompt_eol_mark=0
  typeset -gi _metalterm_prompt_eol_mark_was_set=0
  typeset -g _metalterm_saved_prompt_eol_mark=
  if (( _metalterm_input_dock_mode )); then
    if [[ ${(t)PROMPT_EOL_MARK} != *readonly* ]]; then
      [[ -n ${PROMPT_EOL_MARK+x} ]] && _metalterm_prompt_eol_mark_was_set=1
      _metalterm_saved_prompt_eol_mark=${PROMPT_EOL_MARK-}
      PROMPT_EOL_MARK=
      _metalterm_restore_prompt_eol_mark=1
    elif [[ -o prompt_sp ]]; then
      # A readonly custom marker cannot be replaced, and disabling PROMPT_SP lets zsh's
      # prompt carriage-return overwrite the partial user output. Complete that one
      # startup line instead: the output survives, the repair has nothing to decorate,
      # and the user's option and readonly value never change.
      printf '\n'
    fi
  fi

  _metalterm_restore_startup_prompt_spacer() {
    if (( _metalterm_restore_prompt_eol_mark )); then
      _metalterm_restore_prompt_eol_mark=0
      if (( _metalterm_prompt_eol_mark_was_set )); then
        PROMPT_EOL_MARK=$_metalterm_saved_prompt_eol_mark
      else
        unset PROMPT_EOL_MARK
      fi
    fi
    return 0
  }

  # The shell palette is derived from the same eight roles as chrome.
  # The app exports `#rrggbb` values, which zsh-syntax-highlighting accepts directly;
  # GNU LS_COLORS needs the equivalent SGR components.
  _metalterm_rgb_triplet() {
    local hex=${1#\#}
    printf '%d;%d;%d' \
      $(( 16#${hex[1,2]} )) $(( 16#${hex[3,4]} )) $(( 16#${hex[5,6]} ))
  }

  _metalterm_rgb_sgr() { printf '38;2;%s' "$(_metalterm_rgb_triplet "$1")"; }
  _metalterm_bg_sgr() { printf '48;2;%s' "$(_metalterm_rgb_triplet "$1")"; }

  # `ls` in §6's colours on a machine with nothing installed.
  #
  # `ls` still does the listing and the column layout — the part that is genuinely hard
  # to reproduce, and impossible to reproduce for every flag — and this rewrites the five
  # slot tokens it emits. A function rather than an alias, because an alias would not
  # apply inside scripts and this has to behave there too, by getting out of the way.
  _metalterm_ls() {
    # A pipe, a command substitution or a redirect gets plain `ls`. Colour in a pipe is
    # the caller's to ask for, and re-columning output something is about to parse would
    # be worse than useless.
    if [[ ! -t 1 ]] || [[ ${MT_MANAGE_SHELL_COLORS:-1} == 0 ]]; then
      command ls "$@"
      return $?
    fi

    # `CLICOLOR_FORCE` is what makes `ls` colour into a pipe at all, and it needs a
    # colour-capable `TERM` before it will decide it can. `-C` and `COLUMNS` keep the
    # layout it would have chosen for the terminal; "$@" comes after `-C` so a user's own
    # `-l` or `-1` still wins.
    # Stream through a native byte filter instead of capturing the complete listing in a
    # zsh variable. The old command substitution hid every byte until `ls` exited, then
    # copied the result five times for the palette replacements. On a recursive listing
    # that meant minutes of apparent freezing, a large temporary allocation, and no
    # interruptible foreground job. `sed` keeps memory flat and forwards each line as it
    # arrives.
    #
    # The script is assembled when the first theme arrives. Before that, fall back to
    # plain `ls`; passing an empty script to BSD sed is an error and would hide the listing.
    if (( ${#_metalterm_ls_sed} == 0 )); then
      command ls "$@"
      return $?
    fi

    # Match bytes rather than locale characters. Mounted filesystems may expose names
    # that are not valid UTF-8; BSD sed otherwise aborts the whole stream on them.
    CLICOLOR_FORCE=1 COLUMNS=${COLUMNS:-80} command ls -G -C "$@" \
      | LC_ALL=C command sed "${_metalterm_ls_sed[@]}"
    # Preserve `ls`'s status rather than returning the rewriter's status.
    return ${pipestatus[1]}
  }

  # Bound once. An alias beats a function in zsh's lookup, so the `eza`/`gls` aliases
  # above take precedence wherever those are installed.
  if (( _metalterm_input_dock_mode )); then
    ls() { _metalterm_ls "$@" }
  fi

  _metalterm_apply_shell_colors() {
    (( _metalterm_input_dock_mode )) || return 0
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
    # The design names its classes in roles — directory `l` bold, symlink `a`,
    # executable `ok`, special files `w` @ 0.8, privilege `b` on a `b`-tinted ground — and
    # the `LS_COLORS` below says exactly that. Only GNU `ls` and `eza` read it.
    #
    # macOS ships BSD `ls`, which reads `LSCOLORS`: twelve slots drawn from the eight
    # legacy ANSI colours plus bold, where `l` and `a` cannot be named at all. That is how
    # the first build ended up with bold-cyan directories and bold-red executables — red
    # being the colour this app reserves for failure.
    #
    # So each class gets a slot no other class uses, and `_metalterm_ls` rewrites the five
    # tokens `ls` emits into §6's own colours:
    #
    #   1 dir D · 2 link F · 3,4,6,7,12 special d · 5 exec C · 8,9 privilege b
    #   10,11 sticky and other-writable directories D, the same as any directory
    export LSCOLORS='DxFxdxdxCxdxdxbxbxDxDxdx'

    # What BSD `ls` emits for each slot, and what §6 wants instead. Built here, once per
    # theme change, rather than on every `ls`.
    typeset -g _metalterm_ls_from_dir=$'\e[1m\e[33m'
    typeset -g _metalterm_ls_from_link=$'\e[1m\e[35m'
    typeset -g _metalterm_ls_from_exec=$'\e[1m\e[32m'
    typeset -g _metalterm_ls_from_special=$'\e[33m'
    typeset -g _metalterm_ls_from_privilege=$'\e[31m'
    typeset -g _metalterm_ls_to_dir=$'\e['"1;${l}m"
    typeset -g _metalterm_ls_to_link=$'\e['"${a}m"
    typeset -g _metalterm_ls_to_exec=$'\e['"${ok}m"
    typeset -g _metalterm_ls_to_special=$'\e['"${special}m"
    typeset -g _metalterm_ls_to_privilege=$'\e['"${b};${privilege_bg}m"

    # Assemble the streaming rewrite once per theme change. Bold forms stay first:
    # `\e[33m` is a suffix of `\e[1m\e[33m`, so replacing the plain token first would
    # leave a stray bold attribute. `[` is the only BRE metacharacter in these tokens.
    typeset -ga _metalterm_ls_sed=()
    local _mt_from _mt_to
    for _mt_from _mt_to in \
      "$_metalterm_ls_from_dir" "$_metalterm_ls_to_dir" \
      "$_metalterm_ls_from_link" "$_metalterm_ls_to_link" \
      "$_metalterm_ls_from_exec" "$_metalterm_ls_to_exec" \
      "$_metalterm_ls_from_special" "$_metalterm_ls_to_special" \
      "$_metalterm_ls_from_privilege" "$_metalterm_ls_to_privilege"
    do
      _metalterm_ls_sed+=(-e "s/${_mt_from//\[/\\[}/${_mt_to}/g")
    done

    # `eza` and GNU `ls` read `LS_COLORS`, so they land §6 exactly — including the
    # extension classes BSD `ls` cannot express. Prefer them when present; the wrapper is
    # what every other machine gets.
    if (( $+commands[eza] )); then
      alias ls='eza'
    elif (( $+commands[gls] )); then
      alias ls='gls --color=auto'
    fi
    # GNU treats an entry as a suffix rule only when its key starts with `*`; every other
    # key must be one of its two-letter indicators. `.*` is a real glob in eza but an
    # unknown indicator in GNU `ls`, which rejects the whole value and turns all colours
    # off. Keep this shared string in GNU's strict grammar.
    export LS_COLORS="di=${l};1:ln=${a}:or=${b}:mi=${b}:ex=${ok}:so=${special}:pi=${special}:bd=${special}:cd=${special}:su=${b};${privilege_bg}:sg=${b};${privilege_bg}:tw=${b};${privilege_bg}:ow=${b};${privilege_bg}:st=${b};${privilege_bg}:*.zip=${w}:*.tar=${w}:*.gz=${w}:*.zst=${w}:*.xz=${w}:*.7z=${w}:*.png=${media}:*.jpg=${media}:*.jpeg=${media}:*.gif=${media}:*.webp=${media}:*.mp4=${media}:*.mov=${media}:*.mp3=${media}:*.wav=${media}:*.toml=${d}:*.yaml=${d}:*.yml=${d}:*.json=${d}:*.ini=${d}:*.lock=${build}"

    # eza accepts full globs, so keep the dotfile class there without poisoning GNU `ls`.
    # Capture the user's eza config once, just as FZF's base below is captured once: a live
    # theme change rebuilds our colours from that base instead of appending another copy.
    # `EXA_COLORS` is eza's legacy fallback when `EZA_COLORS` is unset. User mappings come
    # last and therefore still win; `reset` alone must remain the first entry to retain its
    # documented meaning. `*.lock` follows `.*` as it did in the old shared string.
    if [[ -z ${_metalterm_eza_base_set+x} ]]; then
      if [[ -n ${EZA_COLORS+x} ]]; then
        typeset -g _metalterm_eza_base=$EZA_COLORS
      else
        typeset -g _metalterm_eza_base=${EXA_COLORS:-}
      fi
      typeset -g _metalterm_eza_base_set=1
    fi
    if [[ $_metalterm_eza_base == reset ]]; then
      export EZA_COLORS="reset:.*=${d}:*.lock=${build}"
    elif [[ $_metalterm_eza_base == reset:* ]]; then
      export EZA_COLORS="reset:.*=${d}:*.lock=${build}:${_metalterm_eza_base#reset:}"
    else
      export EZA_COLORS=".*=${d}:*.lock=${build}${_metalterm_eza_base:+:$_metalterm_eza_base}"
    fi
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

  # Status first, `A` last. A hook appended later (`source ~/.zshrc` re-adding pure's)
  # otherwise prints under `A`, and the dock hides that row as prompt.
  _metalterm_order_precmd() {
    # Under a user's `ksh_arrays`, `[1]` is the second hook and `${arr:#…}` only the first.
    setopt localoptions no_ksh_arrays
    [[ ${precmd_functions[1]-} == _metalterm_precmd_start
      && ${precmd_functions[-1]-} == _metalterm_precmd_prompt_end ]] && return 0
    precmd_functions=(
      _metalterm_precmd_start
      ${${precmd_functions:#_metalterm_precmd_start}:#_metalterm_precmd_prompt_end}
      _metalterm_precmd_prompt_end
    )
  }

  _metalterm_precmd_start() {
    local command_status=$?
    # Fallback for a user-owned `precmd`: zsh has already snapshotted the hooks, so this
    # repairs the next prompt rather than this one.
    _metalterm_order_precmd
    if [[ -n ${METALTERM_STARTUP_EPOCH-} \
      && -z ${_metalterm_startup_precmd_traced-} ]]; then
      typeset -g _metalterm_startup_precmd_traced=1
      zmodload -i zsh/datetime
      printf '\e]7785;%.3f;%s\a' \
        "$(( 1000.0 * (EPOCHREALTIME - METALTERM_STARTUP_EPOCH) ))" 'precmd:begin'
    fi
    _metalterm_reload_theme
    # `precmd` survives what takes the zle hooks away — measured, and the same seam
    # ghostty's integration relies on — so this is where they get put back. It runs before
    # `line-init` does, so the dock returns on the very next prompt rather than the next
    # tab. A hook added beside ours by `add-zle-hook-widget` leaves the dispatcher's name
    # alone, so composing with a plugin does not trip this; only losing or replacing a
    # widget does.
    if (( ${_metalterm_line_editor_ready:-0} )); then
      _metalterm_zle_signature
      [[ $REPLY == "${_metalterm_zle_installed-}" ]] || _metalterm_install_zle_hooks
      # Not part of the signature above, and it cannot be: the paste report hangs off a
      # zstyle, and `zstyle :bracketed-paste-magic paste-finish theirs` — the idiom every
      # example of that widget shows — replaces the list while every widget name stays put.
      # Two builtins, no fork, and it returns at the first subscript once ours is in.
      _metalterm_install_paste_finish
    fi
    if (( _metalterm_command_running )); then
      printf '\e]133;D;%d\a' "$command_status"
      _metalterm_command_running=0
    fi
    # OSC 7 keeps the terminal's idea of the working directory current — the status bar's
    # path and the branch it polls git for both hang off this, and without it the bar is
    # blank however well the 133 markers land. bash and fish have always reported it.
    printf '\e]7;file://%s%s\e\\' "${HOST:-localhost}" "$PWD"
  }

  # Python activation edits `PS1`, but MetalTerm deliberately owns the visible prompt so
  # the hidden grid row and the Input Dock cannot disagree. Preserve the useful part as
  # structured session context instead. This runs only at a command boundary, and the
  # cached value makes unchanged prompts write nothing.
  _metalterm_report_virtual_env() {
    # A dockless zsh still paints Python's PS1 prefix in the terminal grid. Reporting it
    # to chrome as well would show the same environment twice. This context exists only
    # for the mode where MetalTerm deliberately replaces that visible prompt.
    (( _metalterm_input_dock_mode )) || return 0
    setopt localoptions extendedglob
    local label=
    if [[ -n ${VIRTUAL_ENV-} ]]; then
      local fallback=${${VIRTUAL_ENV%/}:t}
      local name=${VIRTUAL_ENV_PROMPT:-$fallback}
      name=${name##[[:space:]]##}
      name=${name%%[[:space:]]##}
      # A whitespace-only custom prompt conveys no name. Falling back keeps a malformed
      # activation script from leaving a meaningless `()` in the bar.
      [[ -z $name ]] && name=$fallback
      # Current CPython activation scripts store the decorated prompt plus trailing
      # whitespace; some environment managers store only the bare name. Accept both
      # without doubling the customary parentheses.
      if [[ -z $name ]]; then
        label=
      elif [[ $name == \(*\) ]]; then
        label=$name
      else
        label="($name)"
      fi
    fi
    if (( _metalterm_virtual_env_reported )) \
      && [[ $label == $_metalterm_reported_virtual_env ]]; then
      return 0
    fi
    _metalterm_virtual_env_reported=1
    _metalterm_reported_virtual_env=$label
    _metalterm_escape_report "$label"
    printf '\e]7786;venv;%s\a' "$REPLY"
  }

  # Runs after every other precmd, so it has the last word on what the prompt is.
  #
  # The terminal draws the prompt, so the shell must not. A theme that rebuilds `PROMPT`
  # on every prompt — starship does; powerlevel10k does not need this layer, measured —
  # is overwritten here rather than argued with. `_metalterm_prompt` is whatever the
  # wrapper settled on after `shell.startup_command` had its say, so a user who overrode
  # the prompt keeps their override; it is only unset if the integration was sourced
  # without the wrapper, and then this touches nothing.
  _metalterm_precmd_prompt_end() {
    if [[ -n ${METALTERM_STARTUP_EPOCH-} \
      && -n ${_metalterm_startup_precmd_traced-} ]]; then
      zmodload -i zsh/datetime
      printf '\e]7785;%.3f;%s\a' \
        "$(( 1000.0 * (EPOCHREALTIME - METALTERM_STARTUP_EPOCH) ))" 'precmd:end'
      unset _metalterm_startup_precmd_traced
    fi
    # `A` belongs immediately before the prompt, after every user precmd has finished.
    # Pure deliberately prints a newline from its precmd; emitting `A` in the status hook
    # above marked the blank row it left behind, so the semantic status colour was applied
    # there while the visible `❯` on the next row kept the ordinary foreground.
    printf '\e]133;A;cl=line;mt=click-v1\a'
    # Only when something actually replaced it. Assigning `PROMPT` on every prompt even
    # when the value is identical is not free: it made a live-resize drag leave three
    # copies of the output on screen where one belonged, which `mt-gpu`'s
    # `a_wide_drag_does_not_duplicate_the_output_behind_it` catches. The prefix test
    # allows for the marker this function appends below.
    if (( _metalterm_input_dock_mode )) \
      && [[ -n ${_metalterm_prompt+x} && $PROMPT != ${_metalterm_prompt}* ]]; then
      PROMPT=$_metalterm_prompt
      RPROMPT=$_metalterm_rprompt
    fi
    if [[ $PROMPT == *${_metalterm_prompt_end} ]]; then
      PROMPT=${PROMPT%${_metalterm_prompt_end}}
    fi
    PROMPT+=$_metalterm_prompt_end
  }

  _metalterm_preexec() {
    _metalterm_reload_theme
    _metalterm_remember_history "$1"
    printf '\e]133;C\a'
    _metalterm_command_running=1
  }

  # Binds `key` to `widget`, but only while the key still sits on one of zsh's own stock
  # widgets for it — the listed names, or nothing at all.
  #
  # The terminal fills gaps; it does not take keys away. Once the user's `.zshrc` is read,
  # every `bindkey` here lands on a keymap someone else may already have arranged — their
  # own binding, or a plugin's — and overwriting it is how a terminal that "supports your
  # config" stops being one. Only zsh's untouched default counts as free. Note that a
  # framework's binding is *not* stock: oh-my-zsh putting `up-line-or-beginning-search` on
  # `Up` is the user's choice, arriving through their config, and it stays.
  #
  # `MT_KEYBINDINGS=0` gives every key back, including the ones nothing else claimed.
  _metalterm_bindkey_if_stock() {
    [[ ${MT_KEYBINDINGS:-1} == 0 ]] && return 1
    local key=$1 widget=$2
    shift 2
    # Two things here are load-bearing, both measured after they silently bound nothing at
    # all — which is the failure mode to watch for: every key looks taken, so the terminal
    # quietly ships with none of its own keys and no error anywhere.
    #
    # No `--`: zsh's `bindkey` does not read it as an option terminator. And the strip
    # goes through a plain variable, because `${$(bindkey ...)##* }` returns the whole
    # line unchanged rather than the last word. None of these keys start with `-`.
    local raw=$(bindkey "$key" 2>/dev/null)
    local current=${raw##* }
    local stock
    for stock in undefined-key "$@"; do
      if [[ $current == $stock ]]; then
        bindkey "$key" "$widget"
        return 0
      fi
    done
    return 1
  }

  # Finish zsh's semantic completion setup on demand. Completion functions already know
  # git subcommands, command options, aliases, PATH and filesystem context; copying any
  # of that into the terminal would be slower and less correct. A first-ever `compinit`
  # can spend well over 100 ms scanning fpath, though, so it belongs to the first Tab that
  # asks for completion rather than to every new window's prompt-critical path.
  _metalterm_setup_completion_now() {
    local completion_started=
    if (( ! $+functions[compdef] )); then
      if [[ -n ${MT_STARTUP_TRACE-} ]]; then
        zmodload -i zsh/datetime
        completion_started=$EPOCHREALTIME
      fi
      autoload -Uz compinit || return
      local cache_root=${METALTERM_USER_ZDOTDIR:-$HOME}
      local dump=${METALTERM_COMPLETION_DUMP:-"$cache_root/.zcompdump-metalterm-$ZSH_VERSION"}
      if [[ -s $dump ]]; then
        compinit -C -d "$dump" || return
      else
        # Ignore insecure third-party completion directories instead of stopping an
        # interactive app startup to ask a question on the hidden shell prompt.
        compinit -i -d "$dump" || return
      fi
    fi
    zmodload -i zsh/complist 2>/dev/null || true
    zstyle ':completion:*' menu select=1
    zstyle ':completion:*' group-name ''
    zstyle ':completion:*' list-colors "${(s.:.)LS_COLORS}"
    zstyle ':completion:*' matcher-list 'm:{a-zA-Z}={A-Za-z}'
    zstyle ':completion:*' use-cache yes
    # Replace only the lazy widget still owned by us. If a live config rebinds either key
    # before its first use, that newer binding wins just as it did during startup.
    _metalterm_bindkey_if_stock '^I' menu-complete \
      _metalterm_lazy_complete expand-or-complete complete-word || true
    _metalterm_bindkey_if_stock '^[[Z' reverse-menu-complete \
      _metalterm_lazy_reverse_complete || true
    if [[ -n $completion_started ]]; then
      printf '\e]7785;%.3f;%s\a' \
        "$(( 1000.0 * (EPOCHREALTIME - completion_started) ))" \
        'completion:first-tab-ready'
    fi
    return 0
  }

  _metalterm_lazy_complete() {
    _metalterm_setup_completion_now || return
    zle menu-complete
  }

  _metalterm_lazy_reverse_complete() {
    _metalterm_setup_completion_now || return
    zle reverse-menu-complete
  }

  # Respect completion a user's config already installed. Otherwise register two tiny
  # trampolines now and leave the fpath scan, dump creation and function loading until the
  # first Tab or Shift-Tab. Enter then accepts the highlighted match exactly as before,
  # and the ordinary redraw hook publishes the resulting BUFFER to the custom dock.
  _metalterm_setup_completion() {
    [[ ${MT_COMPLETION:-1} == 0 ]] && return 0
    if (( $+functions[compdef] )); then
      return 0
    fi
    zle -N _metalterm_lazy_complete
    zle -N _metalterm_lazy_reverse_complete
    _metalterm_bindkey_if_stock '^I' _metalterm_lazy_complete \
      menu-complete expand-or-complete complete-word || true
    _metalterm_bindkey_if_stock '^[[Z' _metalterm_lazy_reverse_complete \
      reverse-menu-complete || true
    return 0
  }

  _metalterm_remember_history() {
    local command=$1
    [[ -z $command || $command == $_metalterm_history_recent[1] ]] && return 0
    _metalterm_history_recent=("$command" "${_metalterm_history_recent[@]:0:$_metalterm_history_max-1}")
  }

  _metalterm_setup_history() {
    zmodload -i zsh/parameter 2>/dev/null
    if [[ -z ${HISTFILE:-} ]]; then
      HISTFILE=${METALTERM_HISTORY_FILE:-"${METALTERM_USER_ZDOTDIR:-$HOME}/.zsh_history"}
      HISTSIZE=2000
      SAVEHIST=2000
      setopt append_history inc_append_history hist_ignore_dups hist_reduce_blanks
    fi
    if (( ${#history} <= 1 )) && [[ -r $HISTFILE ]]; then
      # zsh reads $HISTFILE itself once startup ends, so the seed comes from a scratch list
      # (popped at return, unsaved: `fc -p` unsets HISTFILE); the live one would list it twice.
      local file=$HISTFILE
      fc -ap
      HISTSIZE=$_metalterm_history_max
      fc -R "$file" 2>/dev/null
    fi

    # Seed newest-first once. `fc` is a zsh builtin; the bounded 256-line result is the
    # only startup work, and the live lookup below never touches the full history again.
    local -a loaded
    loaded=("${(@f)$(fc -ln -$_metalterm_history_max 2>/dev/null)}")
    local command
    for command in "${loaded[@]}"; do
      _metalterm_remember_history "$command"
    done
  }

  # A history prefix lookup in a bounded newest-first array. `(r)` asks zsh's C
  # implementation for one matching value; there is no shell loop, process, filesystem
  # read or render-thread work per key. Existing zsh-autosuggestions remains authoritative
  # when the user loaded it from .metaltermrc.
  _metalterm_history_suggest() {
    # The custom dock is the only surface that draws our suffix. Putting it in ZLE's
    # POSTDISPLAY also paints it into the hidden terminal row; when Enter reveals that
    # row as committed history, the unaccepted suffix appears to have been executed.
    POSTDISPLAY=
    if [[ -z $BUFFER || $CURSOR -ne ${#BUFFER} || $BUFFER == ' '* || $BUFFER == *$'\n'* ]]; then
      _metalterm_suggested_for=
      _metalterm_suggested_suffix=
      return 0
    fi
    if [[ $BUFFER != $_metalterm_suggested_for ]]; then
      local pattern="${(b)BUFFER}?*"
      local candidate=${_metalterm_history_recent[(r)${~pattern}]}
      _metalterm_suggested_for=$BUFFER
      _metalterm_suggested_suffix=
      if [[ -n $candidate ]]; then
        _metalterm_suggested_suffix=${candidate[${#BUFFER}+1,-1]}
      fi
    fi
  }

  _metalterm_accept_suggestion() {
    if [[ -n $_metalterm_suggested_suffix && $CURSOR -eq ${#BUFFER} ]]; then
      BUFFER+=$_metalterm_suggested_suffix
      CURSOR=${#BUFFER}
      _metalterm_suggested_for=
      _metalterm_suggested_suffix=
    else
      zle .forward-char
    fi
  }

  _metalterm_accept_suggestion_end() {
    if [[ -n $_metalterm_suggested_suffix && $CURSOR -eq ${#BUFFER} ]]; then
      _metalterm_accept_suggestion
    else
      zle .end-of-line
    fi
  }

  _metalterm_accept_suggestion_word() {
    if [[ -z $_metalterm_suggested_suffix || $CURSOR -ne ${#BUFFER} ]]; then
      zle .forward-word
      return
    fi
    setopt localoptions extendedglob
    local take=$_metalterm_suggested_suffix
    if [[ $_metalterm_suggested_suffix == (#b)([[:space:]]#)([^[:space:]]##)(*) ]]; then
      take=$match[1]$match[2]
    fi
    BUFFER+=$take
    CURSOR=${#BUFFER}
    _metalterm_suggested_suffix=${_metalterm_suggested_suffix#$take}
    _metalterm_suggested_for=
  }

  # Escapes one OSC parameter into REPLY without a command substitution (and therefore
  # without a fork/subshell) on the per-key reporting path.
  _metalterm_escape_report() {
    local text=$1
    text=${text//\\/\\\\}
    text=${text//$'\n'/\\n}
    text=${text//$'\r'/\\r}
    text=${text//$'\t'/\\t}
    text=${text//$'\e'/\\e}
    text=${text//$'\a'/\\a}
    text=${text//[[:cntrl:]]/}
    REPLY=${text//;/\\x3b}
  }

  # Reports the line editor's buffer, which is what the pinned input draws.
  #
  # The terminal used to read the typed text back off the screen, starting from wherever
  # OSC 133's `B` marker said the prompt ended. That marker rides on `PROMPT`, and a theme
  # that rebuilds `PROMPT` in its own precmd — powerlevel10k does, every prompt — drops
  # it; then the boundary is a guess, and a right-hand prompt lands in the input as if the
  # user had typed it. A string off `$BUFFER` has no boundary to guess.
  #
  _metalterm_report_buffer() {
    _metalterm_report_edit_line "$BUFFER" "$CURSOR" live
  }

  # The report itself, off a buffer and a cursor that are not always the ones zle is
  # holding: `_metalterm_report_paste` reports a line that has not been inserted yet.
  #
  # `live` in `$3` is what says the suffix sources may be read. The paste caller must not
  # pass it: at `paste-finish` time `POSTDISPLAY` still holds the suffix computed for the
  # line *before* the paste, and an end-of-line paste satisfies `cursor == ${#buffer}` —
  # so without the flag the dock would ghost the old suggestion against the new line.
  #
  # `$1` is tested before it is copied. This is the per-keystroke path, and a buffer past
  # the cap is discarded: copying it first cost 5.6 ms against 3.2 ms for a megabyte,
  # measured, all of it inside a blocking zle hook.
  #
  # See `crates/mt-core/src/editline.rs` for the wire format.
  _metalterm_report_edit_line() {
    if (( ${#1} > _metalterm_buffer_max )) || [[ $1 == *$'\n'* ]]; then
      if (( ! _metalterm_reported_plain )); then
        printf '\e]7784;off\a'
      fi
      _metalterm_reported_plain=1
      _metalterm_reported_cursor=-1
      _metalterm_reported_buffer=
      _metalterm_reported_suggestion=
      return 0
    fi
    local buffer=$1
    # An assignment, not `(( cursor = ... ))`: that form returns *non-zero* for a cursor of
    # 0 — the caret at the start of the line — and a shell run with `err_return` would take
    # it for a failed report.
    integer cursor=$(( $2 < _metalterm_buffer_max ? $2 : _metalterm_buffer_max ))
    if (( _metalterm_reported_plain )); then
      _metalterm_reported_plain=0
      _metalterm_reported_cursor=-1
    fi
    local text=${buffer[1,$_metalterm_buffer_max]}
    local suggestion=
    # An empty buffer has no suffix to complete, whichever source holds one. Both can
    # still be carrying the previous line's: this hook does not run between `line-finish`
    # and the next `line-init`, and neither does whatever clears them.
    if [[ ${3-} == live && -n $buffer ]] && (( cursor == ${#buffer} )); then
      if (( _metalterm_owns_suggestion )); then
        suggestion=${_metalterm_suggested_suffix[1,$_metalterm_suggestion_max]}
      else
        suggestion=${POSTDISPLAY[1,$_metalterm_suggestion_max]}
      fi
    fi
    if (( cursor == _metalterm_reported_cursor )) \
      && [[ $text == $_metalterm_reported_buffer \
        && $suggestion == $_metalterm_reported_suggestion ]]; then
      return 0
    fi
    _metalterm_reported_cursor=$cursor
    _metalterm_reported_buffer=$text
    _metalterm_reported_suggestion=$suggestion

    _metalterm_escape_report "$text"
    text=$REPLY
    _metalterm_escape_report "$suggestion"
    suggestion=$REPLY
    printf '\e]7784;buf;%d;%s;%s\a' "$cursor" "$text" "$suggestion"
  }

  # A paste the pinned input would otherwise not see until the next keystroke.
  #
  # oh-my-zsh binds `bracketed-paste-magic` for every user it has (`lib/misc.zsh`, unless
  # `DISABLE_MAGIC_FUNCTIONS=true`), and that widget ends in `zle .read-command` — a
  # *blocking* read, waiting for the next key so it can drop the paste's highlight. Until
  # that key arrives the widget has not returned, so zle never reaches `line-pre-redraw`
  # and no report is written: zsh's buffer and the grid both hold the pasted text while
  # the dock still draws the line without it, and ⌘V looks like it took two presses.
  #
  # `paste-finish` is the last hook that widget runs *before* the block, and `$PASTED` is
  # what it is about to insert at the cursor — so the line reported here is the line the
  # next redraw reports, which is what leaves the dedupe above with nothing to say when
  # that redraw finally comes.
  #
  # Measured against the buffer the widget actually ends up with: mid-line, over an active
  # region (zle has already dropped it by the time this runs), through `url-quote-magic` —
  # which oh-my-zsh binds to `self-insert` in the same block, and whose quoting is already
  # in `$PASTED` here, because the widget assigns `PASTED=$BUFFER` after reprocessing.
  _metalterm_report_paste() {
    # A numeric argument makes `.bracketed-paste` shell-quote what it inserts, and nothing
    # here can predict that: `⎋3 ⌘V` of `hello world` lands as `'hello world'` at 13, not
    # at 11. Reporting the raw text would put a line in the dock that Enter does not run,
    # which is worse than the stale line this whole function exists to prevent — so the
    # rare case keeps the old behaviour and waits for the next keystroke.
    (( ${NUMERIC:-1} != 1 )) && return 0
    # Ours, not the widget's: `_metalterm_escape_report` writes `$REPLY`, and
    # `bracketed-paste-magic` holds one of its own (`local PASTED REPLY`).
    local REPLY
    _metalterm_report_edit_line "${LBUFFER}${PASTED}${RBUFFER}" \
      $(( ${#LBUFFER} + ${#PASTED} ))
    # `bracketed-paste-magic` runs these as `$hook || break`, so a non-zero status here
    # would silently drop every hook the user has after ours.
    return 0
  }

  # A zstyle rather than a widget, so this composes with whatever the user has on
  # `paste-finish` instead of replacing it, and costs nothing on a shell that leaves the
  # builtin paste widget alone — nothing reads the style there.
  #
  # Appended last on purpose: `quote-paste` and anything like it rewrite `$PASTED`, and a
  # report taken ahead of them would describe text the widget then does not insert. The
  # price is that a hook of theirs returning non-zero breaks the `$hook || break` loop
  # before ours runs, which costs the paste its report — the old lag, not a wrong line.
  #
  # `|| hooks=()` because `zstyle -a` returns non-zero for a style nobody has set, which is
  # the common case, and this is the first statement of the installer below: under
  # `err_return` that status would take the *whole* dock down, not just the paste.
  _metalterm_install_paste_finish() {
    local -a hooks
    zstyle -a :bracketed-paste-magic paste-finish hooks || hooks=()
    (( ${hooks[(I)_metalterm_report_paste]} )) && return 0
    zstyle :bracketed-paste-magic paste-finish "${hooks[@]}" _metalterm_report_paste
  }

  # `accept-line` leaves the buffer behind; nothing else would say it is gone until the
  # next prompt, and the input would hold the command that is already running.
  _metalterm_report_done() {
    _metalterm_reported_plain=0
    _metalterm_reported_cursor=-1
    _metalterm_reported_buffer=
    _metalterm_reported_suggestion=
    # The suffix was offered against the line Enter has just ended. `line-pre-redraw` is
    # what normally retires it, and it does not run again until the user types — so the
    # next prompt's `line-init` report would publish it against an empty buffer.
    _metalterm_suggested_for=
    _metalterm_suggested_suffix=
    printf '\e]7784;buf;0;;\a'
  }

  # A new prompt must report even when nothing changed. `term.rs` drops the reported buffer
  # on every OSC 133 `A` — the shell drawing this prompt may not be the one that drew the
  # last, and `exec bash` keeps the marker while losing the reports — and its comment states
  # the assumption this restores: a shell that reports re-establishes it immediately. The
  # dedupe below cannot, because "empty again" equals "empty", which is every Ctrl+C at an
  # empty prompt: measured 2026-08-15 against a real zsh, `A` arrives and no report follows,
  # so the dock has nothing to draw until a keystroke changes the buffer.
  #
  # Costs one report per prompt. The dedupe exists for redraws — highlighting, suggestions,
  # keymap changes — and those still hit it.
  _metalterm_report_line_init() {
    if [[ -n ${METALTERM_STARTUP_EPOCH-} ]]; then
      zmodload -i zsh/datetime
      printf '\e]7785;%.3f;%s\a' \
        "$(( 1000.0 * (EPOCHREALTIME - METALTERM_STARTUP_EPOCH) ))" \
        'line-editor:first-report'
      unset METALTERM_STARTUP_EPOCH
    fi
    # The first prompt has already been repaired and drawn when `line-init` runs. Restore
    # the user's marker/option now, before they can edit or execute anything, instead of
    # leaving a shell-visible option changed until the first `preexec` (or forever when
    # the first action is Ctrl-D).
    _metalterm_restore_startup_prompt_spacer
    # User hooks such as direnv may activate or replace an environment during precmd.
    # `line-init` is after all of them even when a late-loaded plugin appended its hook
    # after our nominally-last precmd, so chrome describes the prompt actually on screen.
    _metalterm_report_virtual_env
    _metalterm_reported_cursor=-1
    _metalterm_reported_buffer=
    _metalterm_reported_suggestion=
    _metalterm_report_buffer
  }

  # `add-zle-hook-widget` appends to a list the dispatcher walks, so this composes with
  # powerlevel10k and zsh-syntax-highlighting whichever order they load in. Capturing
  # `widgets[zle-line-init]` and rebinding it — what this file used to do — does not: a
  # plugin that binds afterwards simply replaces the binding, which is how the `B` marker
  # came to go missing in the first place.
  _metalterm_setup_line_editor() {
    (( _metalterm_input_dock_mode )) || return 0
    (( ${_metalterm_line_editor_ready:-0} )) && return 0
    # User options are global by default in zsh. `ERR_RETURN` makes harmless probes such
    # as an empty history lookup or an unclaimed optional key abort the whole installer;
    # keep their status local without changing the user's option after this function.
    setopt localoptions no_err_return
    typeset -gi _metalterm_line_editor_ready=1
    _metalterm_setup_completion

    if [[ ${MT_HISTORY_SUGGESTIONS:-1} == 0 ]] \
      || (( $+functions[_zsh_autosuggest_fetch] || $+functions[_zsh_autosuggest_start] )); then
      _metalterm_owns_suggestion=0
    else
      _metalterm_owns_suggestion=1
      _metalterm_setup_history
      zle -N _metalterm_accept_suggestion
      zle -N _metalterm_accept_suggestion_end
      zle -N _metalterm_accept_suggestion_word
      # Both encodings of every arrow. A terminal in *application* cursor mode sends
      # `^[OC` for Right where normal mode sends `^[[C`, and zsh's line editor switches
      # the terminal into application mode for the length of each line — `zle-line-init`
      # runs `echoti smkx`, which oh-my-zsh installs and which nothing installed while the
      # user's config went unread. Binding only the `^[`-bracket form is why Right stopped
      # accepting a suggestion the moment a real config was loaded.
      _metalterm_bindkey_if_stock '^[[C' _metalterm_accept_suggestion forward-char || true
      _metalterm_bindkey_if_stock '^[OC' _metalterm_accept_suggestion forward-char || true
      _metalterm_bindkey_if_stock '^[[F' _metalterm_accept_suggestion_end end-of-line || true
      _metalterm_bindkey_if_stock '^[OF' _metalterm_accept_suggestion_end end-of-line || true
      _metalterm_bindkey_if_stock '^E' _metalterm_accept_suggestion_end end-of-line || true
      _metalterm_bindkey_if_stock '^[[1;3C' _metalterm_accept_suggestion_word forward-word || true
      _metalterm_bindkey_if_stock '^[[A' history-beginning-search-backward up-line-or-history || true
      _metalterm_bindkey_if_stock '^[OA' history-beginning-search-backward up-line-or-history || true
      _metalterm_bindkey_if_stock '^[[B' history-beginning-search-forward down-line-or-history || true
      _metalterm_bindkey_if_stock '^[OB' history-beginning-search-forward down-line-or-history || true
    fi

    _metalterm_install_zle_hooks
  }

  # Private cursor steps used only by click-to-move. They bypass ordinary arrow bindings,
  # so Right cannot accept an autosuggestion and a plugin cannot turn a click into history
  # navigation. The sequences are intentionally absent from real keyboards.
  _metalterm_click_left() {
    (( CURSOR > 0 )) && (( CURSOR-- ))
    return 0
  }
  _metalterm_click_right() {
    (( CURSOR < ${#BUFFER} )) && (( CURSOR++ ))
    return 0
  }

  # One compact terminal-to-ZLE edit for a selection in the custom input dock. The
  # trigger and its short ASCII payload arrive in the same PTY write; a bounded read
  # consumes `<first>;<end>~`, validates it against the live BUFFER, then changes BUFFER
  # and CURSOR once. Ordinary Backspace, user key bindings and the kill ring are never
  # involved. A truncated or malformed payload is rejected and changes nothing.
  _metalterm_delete_selection() {
    setopt localoptions no_err_return
    local payload= ch= first_text last_text prefix suffix
    integer i valid=1
    for (( i = 0; i < 10; i++ )); do
      # `read -t` is explicitly unavailable inside ZLE. Check its two immediate-input
      # counters instead, so a truncated private packet can never block the editor or
      # consume the user's next physical key.
      (( PENDING > 0 || KEYS_QUEUED_COUNT > 0 )) || return 0
      read -r -k 1 ch || return 0
      [[ $ch == '~' ]] && break
      if [[ $ch == [0-9] || $ch == ';' ]]; then
        payload+=$ch
      else
        valid=0
      fi
    done
    (( valid )) && [[ $ch == '~' ]] || return 0
    first_text=${payload%%;*}
    last_text=${payload#*;}
    [[ $first_text != $payload && -n $first_text && -n $last_text \
      && $last_text != *';'* ]] || return 0
    [[ $first_text == <-> && $last_text == <-> ]] || return 0
    integer first=$(( 10#$first_text ))
    integer last=$(( 10#$last_text ))
    (( first >= 0 && first < last && last <= ${#BUFFER} )) || return 0
    prefix=${BUFFER[1,$first]}
    suffix=${BUFFER[$(( last + 1 )),-1]}
    BUFFER=$prefix$suffix
    CURSOR=$first
    return 0
  }

  # Mouse motion stays in the renderer. Its release sends one absolute boundary rather
  # than running a separate cursor widget and redraw for every intervening character.
  # Match the reported buffer length before moving, so a queued insertion/deletion
  # cannot reinterpret the boundary in a differently sized command.
  _metalterm_dock_cursor() {
    setopt localoptions no_err_return
    local payload= ch= length_text target_text
    integer i valid=1
    for (( i = 0; i < 10; i++ )); do
      (( PENDING > 0 || KEYS_QUEUED_COUNT > 0 )) || return 0
      read -r -k 1 ch || return 0
      [[ $ch == '~' ]] && break
      if [[ $ch == [0-9] || $ch == ';' ]]; then
        payload+=$ch
      else
        valid=0
      fi
    done
    (( valid )) && [[ $ch == '~' ]] || return 0
    length_text=${payload%%;*}
    target_text=${payload#*;}
    [[ $length_text != $payload && -n $length_text && -n $target_text \
      && $target_text != *';'* ]] || return 0
    [[ $length_text == <-> && $target_text == <-> ]] || return 0
    integer length=$(( 10#$length_text ))
    integer target=$(( 10#$target_text ))
    (( length == ${#BUFFER} && length <= _metalterm_buffer_max \
      && target >= 0 && target <= length )) || return 0
    [[ $BUFFER != *$'\n'* ]] || return 0
    CURSOR=$target
    return 0
  }

  _metalterm_setup_click_move() {
    (( ${_metalterm_click_move_ready:-0} )) && return 0
    setopt localoptions no_err_return
    typeset -gi _metalterm_click_move_ready=1
    zle -N _metalterm_click_left
    zle -N _metalterm_click_right
    local map
    # `main` may name a user-created map rather than one of the three standard roots.
    # The wrapper calls this after shell.startup_command, so its final active map is also
    # covered. Binding an alias and its target twice is harmless.
    for map in emacs viins vicmd main; do
      bindkey -M "$map" '^[[27;9;68~' _metalterm_click_left
      bindkey -M "$map" '^[[27;9;67~' _metalterm_click_right
    done
    if (( _metalterm_input_dock_mode )); then
      zle -N _metalterm_delete_selection
      zle -N _metalterm_dock_cursor
      for map in emacs viins vicmd main; do
        bindkey -M "$map" '^[[27;9;88~' _metalterm_delete_selection
        bindkey -M "$map" '^[[27;9;71~' _metalterm_dock_cursor
      done
    fi
    return 0
  }

  # The three widgets the pinned input rides on, as one string. No fork, no subshell — it
  # is recomputed on every prompt.
  #
  # `bracketed-paste` is deliberately not here. Whoever binds that widget, and whenever,
  # the paste report rides on a zstyle it reads at paste time — so there is nothing to
  # notice, and `_metalterm_precmd_start` re-registers the style directly instead.
  #
  # The hook lists count too: a plugin wrapping the dispatcher and another re-adding it
  # before the next prompt restores every name while queueing a cyclic hook (~4 µs).
  _metalterm_zle_signature() {
    local init finish redraw
    zstyle -s zle-line-init widgets init ' ' || init=
    zstyle -s zle-line-finish widgets finish ' ' || finish=
    zstyle -s zle-line-pre-redraw widgets redraw ' ' || redraw=
    REPLY="${widgets[zle-line-init]-}|${widgets[zle-line-finish]-}|${widgets[zle-line-pre-redraw]-}|$init|$finish|$redraw"
  }

  # Move one of our direct fallback wrappers out of the way before handing the widget
  # back to zsh's hook dispatcher. A helper loaded later preserves the widget it finds as
  # a hook of its own; leaving our wrapper there would report twice, while wrapping an
  # existing `azhw:*` dispatcher can close a dispatcher -> wrapper -> dispatcher cycle.
  _metalterm_leave_zle_fallback() {
    local hook=$1 wrapper=$2 previous=$3
    if [[ ${widgets[zle-$hook]-} == user:$wrapper ]]; then
      if [[ -n $previous ]] && (( $+functions[$previous] )); then
        zle -N "zle-$hook" "$previous"
      elif [[ -n $previous ]] && (( $+widgets[$previous] )); then
        zle -A "$previous" "zle-$hook"
      else
        zle -D "zle-$hook" 2>/dev/null
      fi
    elif [[ ${widgets[zle-$hook]-} == user:azhw:zle-$hook \
      && -n $previous && $previous != azhw:zle-$hook ]] \
      && (( $+functions[$previous] || $+widgets[$previous] )); then
      # A dispatcher created after the fallback preserved our wrapper, whose call to the
      # previous widget is about to disappear with it. Register that widget directly so
      # migration neither drops user behaviour nor keeps the wrapper alive. The `user:`
      # form is how the dispatcher keeps `$WIDGET` (highlighters branch on it) unchanged.
      if (( $+functions[$previous] )); then
        zle -N -- "user:$previous" "$previous"
      else
        zle -A -- "$previous" "user:$previous"
      fi
      add-zle-hook-widget "$hook" "user:$previous"
    fi
    # The dispatcher may already have preserved the fallback under either spelling.
    add-zle-hook-widget -d "$hook" "$wrapper" 2>/dev/null
    add-zle-hook-widget -d "$hook" "user:$wrapper" 2>/dev/null
  }

  _metalterm_zle_noop() { return 0 }

  # A plugin that wrapped a hook (fast-syntax-highlighting, legacy z-sy-h) calls what it
  # wrapped through an alias. Re-queued inside that same dispatcher or wrapper, the alias
  # closes a cycle. The dispatcher runs its hooks anyway, so its alias becomes a no-op;
  # our wrapper's alias keeps only the user widget the wrapper would have called.
  _metalterm_cut_zle_cycles() {
    setopt localoptions no_ksh_arrays
    local hook previous widget value list
    local -A replacement
    integer foreign=0
    # Only a foreign widget bound or queued can call back in; the walk below costs ~0.4 ms.
    for hook in line-init line-finish line-pre-redraw; do
      value=${widgets[zle-$hook]-}
      [[ $value == user:* && $value != user:azhw:zle-$hook \
        && $value != user:_metalterm_zle_* ]] && foreign=1
      zstyle -s "zle-$hook" widgets list '|' || list=
      [[ $list == *:user:* ]] && foreign=1
    done
    (( foreign )) || return 0
    for hook in line-init line-finish line-pre-redraw; do
      case $hook in
        line-init) previous=${_metalterm_prev_line_init-} ;;
        line-finish) previous=${_metalterm_prev_line_finish-} ;;
        *) previous=${_metalterm_prev_redraw-} ;;
      esac
      replacement[user:azhw:zle-$hook]=_metalterm_zle_noop
      # Under a dispatcher, `_metalterm_leave_zle_fallback` registers `previous` itself.
      replacement[user:_metalterm_zle_${hook//-/_}]=_metalterm_zle_noop
      if [[ ${widgets[zle-$hook]-} != user:azhw:zle-$hook && -n $previous ]] \
        && (( $+functions[$previous] )); then
        replacement[user:_metalterm_zle_${hook//-/_}]=$previous
      fi
    done
    # Keys, then one lookup each. A value scan (`(R)`, `(v)`) also walks deleted widgets
    # and segfaults zsh 5.9 after `zle -D` with typeahead pending (measured).
    for widget in ${(k)widgets[@]}; do
      value=${widgets[$widget]-}
      [[ -n ${replacement[$value]-} ]] || continue
      case $widget in
        zle-line-init|zle-line-finish|zle-line-pre-redraw) ;;
        *) zle -N -- "$widget" "${replacement[$value]}" ;;
      esac
    done
    return 0
  }

  # Idempotent, because it runs again whenever something has taken a widget away.
  #
  # `source ~/.zshrc` in a live shell is common and does real damage: oh-my-zsh and prezto
  # both *remove* `zle-line-init` and `zle-line-finish` when their setup runs a second
  # time. Ghostty's integration documents the same behaviour and gives up on it, which is
  # a fair trade there — it costs them OSC 133 marks. Here it costs the pinned input,
  # because `line-init` is what re-establishes the dock after every `OSC 133;A`, and the
  # terminal drops the edit line on each of those by design. One lost hook and the input
  # falls back into the grid for the rest of the session, on every command.
  _metalterm_install_zle_hooks() {
    # `add-zle-hook-widget` internally probes zstyles that routinely do not exist. With a
    # user's `ERR_RETURN` inherited those expected misses abort that stock helper before
    # it can register its first hook.
    setopt localoptions no_err_return
    zmodload -i zsh/parameter 2>/dev/null
    _metalterm_cut_zle_cycles
    # Installed after .metaltermrc, so either our history hook updates its private suffix
    # or an autosuggestion plugin updates POSTDISPLAY before the report snapshots it.
    # `autoload +X` reports whether this invocation loaded the function, not whether the
    # function is callable: it returns 1 when a plugin already loaded it. Inspect the
    # postcondition instead. An unresolved autoload trampoline is deliberately rejected
    # so a config with a broken `fpath` still gets the direct fallback below.
    autoload -Uz +X add-zle-hook-widget 2>/dev/null
    if (( $+functions[add-zle-hook-widget] )) \
      && [[ ${functions[add-zle-hook-widget]} != 'builtin autoload -X'* ]]; then
      _metalterm_leave_zle_fallback \
        line-init _metalterm_zle_line_init "${_metalterm_prev_line_init-}"
      _metalterm_leave_zle_fallback \
        line-finish _metalterm_zle_line_finish "${_metalterm_prev_line_finish-}"
      _metalterm_leave_zle_fallback \
        line-pre-redraw _metalterm_zle_line_pre_redraw "${_metalterm_prev_redraw-}"
      # Delete before adding. Re-installing a hook that is still registered would leave
      # two copies of it, and every keystroke would be reported twice.
      if (( _metalterm_owns_suggestion )); then
        add-zle-hook-widget -d line-pre-redraw _metalterm_history_suggest 2>/dev/null
        add-zle-hook-widget line-pre-redraw _metalterm_history_suggest
      fi
      add-zle-hook-widget -d line-pre-redraw _metalterm_report_buffer 2>/dev/null
      add-zle-hook-widget line-pre-redraw _metalterm_report_buffer
      add-zle-hook-widget -d line-init _metalterm_report_line_init 2>/dev/null
      add-zle-hook-widget line-init _metalterm_report_line_init
      add-zle-hook-widget -d line-finish _metalterm_report_done 2>/dev/null
      add-zle-hook-widget line-finish _metalterm_report_done
    else
      if [[ ${widgets[zle-line-init]-} == user:* \
        && ${widgets[zle-line-init]-} != user:_metalterm_zle_line_init ]]; then
        typeset -g _metalterm_prev_line_init=${widgets[zle-line-init]#user:}
      fi
      if [[ ${widgets[zle-line-finish]-} == user:* \
        && ${widgets[zle-line-finish]-} != user:_metalterm_zle_line_finish ]]; then
        typeset -g _metalterm_prev_line_finish=${widgets[zle-line-finish]#user:}
      fi
      if [[ ${widgets[zle-line-pre-redraw]-} == user:* \
        && ${widgets[zle-line-pre-redraw]-} != user:_metalterm_zle_line_pre_redraw ]]; then
        typeset -g _metalterm_prev_redraw=${widgets[zle-line-pre-redraw]#user:}
      fi
      _metalterm_zle_line_init() {
        setopt localoptions no_err_return
        [[ -n ${_metalterm_prev_line_init-} ]] && "$_metalterm_prev_line_init" "$@"
        _metalterm_report_line_init
        return 0
      }
      _metalterm_zle_line_finish() {
        setopt localoptions no_err_return
        [[ -n ${_metalterm_prev_line_finish-} ]] && "$_metalterm_prev_line_finish" "$@"
        _metalterm_report_done
        return 0
      }
      _metalterm_zle_line_pre_redraw() {
        setopt localoptions no_err_return
        (( _metalterm_owns_suggestion )) && _metalterm_history_suggest
        [[ -n ${_metalterm_prev_redraw-} ]] && "$_metalterm_prev_redraw" "$@"
        _metalterm_report_buffer
        return 0
      }
      zle -N zle-line-init _metalterm_zle_line_init
      zle -N zle-line-finish _metalterm_zle_line_finish
      zle -N zle-line-pre-redraw _metalterm_zle_line_pre_redraw
    fi
    _metalterm_zle_signature
    typeset -g _metalterm_zle_installed=$REPLY
    return 0
  }

  # Status capture must run before user hooks; the prompt boundary and suffix must run
  # after them so `A` names the row zsh is actually about to draw the prompt on.
  _metalterm_order_precmd
  # zsh calls a `precmd` function before it snapshots `precmd_functions` (measured, 5.9),
  # so only here can a hook added by the last command be reordered for this very prompt.
  (( $+functions[precmd] )) || precmd() { _metalterm_order_precmd }
  preexec_functions=(
    _metalterm_preexec
    ${preexec_functions:#_metalterm_preexec}
  )
fi

# The user's own aliases work again from here on; only this file was parsed without them.
(( _metalterm_restore_aliases )) && setopt aliases
unset _metalterm_restore_aliases
