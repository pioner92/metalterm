#!/bin/sh
# Deterministic alternate-screen program for the window resize E2E suite.
#
# It deliberately uses only POSIX sh, stty and terminal bytes. Every SIGWINCH records
# the size observed by the foreground process and repaints both the first and last row;
# the test can therefore distinguish "the renderer resized" from "the TUI received the
# resize and drew for it" without depending on vim/nvim/htop versions or user config.

report=$1
redraw=0

draw() {
    set -- $(stty size)
    rows=$1
    cols=$2
    redraw=$((redraw + 1))
    printf '%s %s %s\n' "$redraw" "$rows" "$cols" >> "$report"
    # Real full-screen programs bracket their clear/repaint so a terminal never presents
    # the first printf without the second. Keeping these as separate writes is deliberate:
    # the live-resize path must honour the bracket across pty reads just like the display
    # link does, or old and new TUI rows alternate while the window is dragged.
    tput Sync 1
    printf '\033[H\033[2Jresize-tui redraw=%s rows=%s cols=%s' "$redraw" "$rows" "$cols"
    printf '\033[%s;1Hbottom rows=%s cols=%s' "$rows" "$rows" "$cols"
    tput Sync 2
}

: > "$report"
printf '\033[?1049h'
trap draw WINCH
draw

while :; do
    if IFS= read -r line; then
        [ "$line" = quit ] && break
    fi
done

trap - WINCH
printf '\033[?1049l'
