#!/bin/sh

report=$1
redraw=0
long='abcdefghijklmnopqrstuvwxyz-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ-abcdefghijklmnopqrstuvwxyz-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ-abcdefghijklmnopqrstuvwxyz-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ'

draw() {
    redraw=$((redraw + 1))
    set -- $(stty size)
    rows=$1
    cols=$2
    tput Sync 1
    # Codex 0.147.0's real inline-resize prologue, captured verbatim from a live pty
    # (RESIZE to 40x110 / 40x70 in codex_main.log): it does not just clear and reprint.
    # It closes the margin, does ED 2 + ED 3 (viewport and scrollback), reopens a
    # full-height DECSTBM margin, walks it back up with `N` reverse-index (ESC M)
    # steps, then narrows the margin to the block's own height before drawing into it.
    # The plain clear+reprint this fixture used before never exercised that margin/
    # reverse-index pair against a live column-count change.
    printf '\033[r\033[0m'
    printf '\033[H\033[2J\033[3J\033[H'
    printf '\033[1;%sr' "$rows"
    printf '\033[1;1H'
    i=0
    while [ $i -lt 10 ]; do
        printf '\033M'
        i=$((i + 1))
    done
    printf '\033[r'
    printf '\033[1;10r'
    printf '\033[1;1H\r\n'
    printf 'OpenAI Codex primary-screen redraw %s\r\n' "$redraw"
    printf 'model: gpt-5.6-sol xhigh  /model to change\r\n'
    printf 'directory: /\r\n\r\n'
    printf 'Tip: resize must not append another transcript block.\r\n'
    printf 'one %s\r\n' "$long"
    printf 'two %s\r\n' "$long"
    printf 'three %s\r\n' "$long"
    printf 'four %s\r\n' "$long"
    # Keep the identity marker in the final short row. The long rows above intentionally
    # wrap and scroll inside the ten-row margin at narrow widths, just like Codex output;
    # putting the marker in the header would let that valid scrolling erase the oracle.
    printf 'CODEX-RESIZE-MONSTER\r\n'
    tput Sync 2
    printf '%s %s %s\n' "$redraw" "$rows" "$cols" >> "$report"
}

trap draw WINCH
draw
while :; do
    if IFS= read -r command && [ "$command" = quit ]; then
        break
    fi
done
printf '\033[r\r\nCODEX-RESIZE-FIXTURE-EXITED\r\n'
