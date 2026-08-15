#!/bin/sh
# Re-record the whole PTY corpus. Run from anywhere; writes into this directory.
#
# Every input this depends on is built here rather than borrowed from the machine, so a
# re-record on another Mac produces the same grids: a fixed 200-line text file, a fixed
# scratch git repository, and a fixed short $HOME (a mkdtemp name varies in length between
# runs and can surface in a pager's status line, where a length change would move a box
# edge in the replayed grid).
#
# Programs are addressed by absolute path on purpose — `vim` in /usr/bin and `nvim` in
# /opt/homebrew/bin are different programs with different output.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=${MT_CORPUS_WORK:-/private/tmp/mt-corpus}
home=${MT_CAPTURE_HOME:-/private/tmp/mt-corpus-home}
cap="python3 $here/capture.py"
export MT_CAPTURE_HOME="$home"

rm -rf "$work" "$home"
mkdir -p "$work" "$home"

python3 - "$work" <<'PY'
import sys
work = sys.argv[1]
rows = ["L%03d %s" % (i, "".join(chr(ord('a') + ((i + k) % 26)) for k in range(48)))
        for i in range(200)]
open(work + "/lines.txt", "w").write("\n".join(rows) + "\n")

# 245-column lines, so a pager has to fold every one of them at any grid this corpus uses.
wide = ["W%03d %s" % (i, "".join(chr(ord('a') + ((i + k) % 26)) for k in range(240)))
        for i in range(60)]
open(work + "/wide.txt", "w").write("\n".join(wide) + "\n")

base = ["line %02d %s" % (i, "x" * 40) for i in range(30)]
base.append("long-a " + "".join(chr(ord('a') + (k % 26)) for k in range(240)))
base.append("long-b " + "".join(chr(ord('A') + (k % 26)) for k in range(240)))
open(work + "/base.txt", "w").write("\n".join(base) + "\n")

edit = list(base)
edit[3] = "line 03 CHANGED " + "y" * 40
edit[10] = "line 10 CHANGED " + "z" * 40
edit[30] = "long-a " + "".join(chr(ord('a') + ((k + 1) % 26)) for k in range(240))
open(work + "/edit.txt", "w").write("\n".join(edit) + "\n")
PY

rm -rf "$work/repo"
mkdir -p "$work/repo"
git init -q "$work/repo"
git -C "$work/repo" config user.email tester@example.invalid
git -C "$work/repo" config user.name Tester
cp "$work/base.txt" "$work/repo/src.txt"
git -C "$work/repo" add src.txt
git -C "$work/repo" commit -q -m base
# Eight further commits so `git log -p` has enough to say that a paced reader can still be
# draining it when the resize lands. Each touches one line, so the diffs stay small.
i=1
while [ $i -le 8 ]; do
    python3 - "$work/repo/src.txt" "$i" <<'PY'
import sys
path, n = sys.argv[1], int(sys.argv[2])
a = open(path).read().split("\n")
a[n] = "line %02d revised in commit %d %s" % (n, n, "q" * 30)
open(path, "w").write("\n".join(a))
PY
    git -C "$work/repo" commit -q -am "revise line $i"
    i=$((i + 1))
done
cp "$work/edit.txt" "$work/repo/src.txt"

git=$(command -v git)

# ------------------------------------------------------------ alternate screen ---

# `V` then `jj` puts vim in visual-line mode over three rows: the selection is drawn in
# reverse video and the mode is announced on the status line. Without it a `-u NONE` vim
# emits no attribute at all, and a fixture of plain characters cannot see a lost pen.
$cap --out "$here/vim-open" --size 100x30 \
    --do wait:1.5 --do 'send:V' --do wait:0.4 --do 'send:jj' --do wait:0.8 \
    --note "vim in visual-line mode: DECSTBM, ED 2, reverse-video selection, status line" \
    -- /usr/bin/vim -u NONE -i NONE -n "$work/lines.txt"

# Output on the primary screen *first*, then the TUI, then two resizes, then quit. The
# grid this ends on is the restored primary — rewrapped 100 -> 64 -> 110 while nobody was
# looking at it, and repainted by no program afterwards. That makes it the one fixture
# whose final state is the model's reflow rather than the program's redraw.
$cap --out "$here/vim-resize" --size 100x30 \
    --do wait:1.4 --do resize:64x20 --do wait:1.2 --do resize:110x34 --do wait:1.2 \
    --do 'send:\x1b:q!\r' --do wait:1.2 \
    --note "resize twice inside vim over a wrapped scrollback, then quit back to it" \
    -- /bin/sh -c "$git -c core.pager=cat -c color.ui=always -C $work/repo diff; exec /usr/bin/vim -u NONE -i NONE -n $work/lines.txt"

$cap --out "$here/nvim-open" --size 100x30 --do wait:2.0 \
    --note "neovim: DECRQM/DECRQSS/XTGETTCAP/DA1/OSC 11 queries, none answered here" \
    -- /opt/homebrew/bin/nvim -u NONE -i NONE -n "$work/lines.txt"

$cap --out "$here/less-page" --size 100x30 \
    --do wait:0.8 --do 'send:\x20' --do wait:0.6 --do 'send:G' --do wait:0.8 \
    --note "less paging forward then to the end: scroll region, status line, EL" \
    -- /usr/bin/less "$work/lines.txt"

$cap --out "$here/pager-over-history" --size 100x30 \
    --do wait:1.0 --do resize:64x24 --do wait:0.8 --do 'send:q' --do wait:1.0 \
    --note "pager over a wrapped scrollback, resized, then quit back to the primary screen" \
    -- /bin/sh -c "$git -c core.pager=cat -c color.ui=always -C $work/repo diff; exec /usr/bin/less $work/wide.txt"

$cap --out "$here/screen-status" --size 100x30 --do wait:2.0 \
    --note "GNU screen as the multiplexer stand-in (tmux is not installed): DECSTR, CUD, reverse-video status" \
    -- /opt/homebrew/bin/screen -c /dev/null -S mtcorpus /usr/bin/less "$work/lines.txt"

# ------------------------------------------------------------- primary screen ---

$cap --out "$here/git-diff" --size 100x30 --do wait:1.2 \
    --note "git diff in colour on the primary screen; two 247-column lines wrap" \
    -- "$git" -c core.pager=cat -c color.ui=always -C "$work/repo" diff

# Paced on purpose: reading slowly makes git block on write, so the resize lands *inside*
# its output rather than after it. That is the "resize while output is arriving" case.
$cap --out "$here/git-log-resize" --size 100x30 --pace 0.02 --chunk 512 \
    --do wait:0.35 --do resize:60x30 --do wait:4.0 \
    --note "resize while primary-screen output is still arriving" \
    -- "$git" -c core.pager=cat -c color.ui=always -C "$work/repo" log -p --stat

ls -l "$here"/*.bytes "$here"/*.meta
