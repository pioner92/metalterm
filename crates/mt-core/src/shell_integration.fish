# MetalTerm semantic shell integration, loaded from a vendor conf.d directory.
#
# Vendor conf.d rather than the user's own config: fish reads it automatically from
# XDG_DATA_DIRS, so nothing of the user's is edited and removing the terminal removes the
# integration with it.
if not set -q METALTERM_SHELL_INTEGRATION_ACTIVE
    set -g METALTERM_SHELL_INTEGRATION_ACTIVE 1
    set -g _metalterm_command_running 0

    # OpenSSH forwards TERM with every requested pty, but it cannot forward the local
    # ~/.terminfo entry that makes xterm-metalterm resolvable. Use the standard base entry
    # for remote sessions so a clean server can start ncurses tools at all. Local programs
    # keep the exact MetalTerm entry, and an existing user function keeps precedence.
    if not functions -q ssh; and command -sq ssh
        function ssh --wraps ssh --description 'Open SSH with a remotely portable TERM'
            switch "$TERM"
                case xterm-metalterm metalterm
                    # `switch` is a local scope in fish. Function scope keeps the
                    # fallback alive for the delegated command and still discards it
                    # before control returns to the user's shell.
                    set --function --export TERM xterm-256color
            end
            command ssh $argv
        end
    end

    function _metalterm_precmd --on-event fish_prompt
        if test $_metalterm_command_running -eq 1
            printf '\033]133;D;%d\a' $_metalterm_last_status
            set -g _metalterm_command_running 0
        end
        printf '\033]133;A;cl=line\a'
        printf '\033]7;file://%s%s\033\\' (hostname) "$PWD"
    end

    function _metalterm_preexec --on-event fish_preexec
        set -g _metalterm_command_running 1
        printf '\033]133;C\a'
    end

    # fish reports the status to `fish_postexec`, not to the next prompt, so it is stashed
    # here for `_metalterm_precmd` to report as D.
    function _metalterm_postexec --on-event fish_postexec
        set -g _metalterm_last_status $status
    end

    # B, the end of the prompt. Wrapping the user's own `fish_prompt` keeps whatever they
    # have configured and appends the marker to its output.
    if not functions -q _metalterm_user_fish_prompt
        functions -c fish_prompt _metalterm_user_fish_prompt
        function fish_prompt
            _metalterm_user_fish_prompt
            printf '\033]133;B\a'
        end
    end
end
