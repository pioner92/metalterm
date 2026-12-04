# Recorded byte streams

Real program output, captured once under a pty and replayed into a grid by the tests.

Replay rather than launching the program: a test that runs `claude` or `codex` for real
depends on the network, on being signed in, and on whichever version is installed that
week. Codex, captured the same way, produced 91 bytes and an auth prompt — which is
exactly the flake this directory exists to avoid. Live programs are for the handful of
scenarios that genuinely need interactivity.

`bin/task_manager-aarch64-apple-darwin` is one of those live programs: the FTXUI
application from the resize regression report. It is third-party code and is **not
redistributed** with this repository (`bin/` is gitignored). Place an arm64 build there, or
point `MT_E2E_TASK_MANAGER` at one, to run the `task_manager` resize scenario in `e2e.rs`;
without it that scenario is reported as a skip. The build used for the original regression
had SHA-256 `fe067d54dc517cb139384b86ef22c3a59f6f4f51c6d49ff728f8eb88f1210a7c`.

`nvim-e2e.vim` gives the live Neovim resize scenario a config-independent status line
that prints Neovim's current `columns` and `lines` on the terminal's last row. The E2E
requires a real `nvim` executable on `PATH` and fails clearly when that prerequisite is
missing; it never reads the user's Neovim configuration or swap/history files.

**The corpus is read by `crates/mt-core/tests/pty_corpus.rs`**, which replays every stream
and asserts against it. That file, not this one, is where each fixture's paired defect is
recorded — the defect that was injected into `mt-core` and *observed* to redden it. A
corpus that cannot go red measures nothing.

## Layout

| file | what it is |
| --- | --- |
| `<name>.meta` | manifest: one `part <cols> <rows> <file>` line per part, in order |
| `<name>.<i>.bytes` | the raw stream of part *i* |
| `capture.py` | the recorder — a pty, a scripted timeline, a mid-stream `TIOCSWINSZ` |
| `capture-corpus.sh` | re-records the whole corpus, inputs and all |

More than one part means the window was resized during the capture. The parts are split at
a read boundary rather than at a byte offset into one file, so a split can never land in
the middle of an escape sequence and fake a defect. **The manifest is written by the
recorder**, so the grid a stream is replayed on cannot drift from prose — `mt-oracle`'s
`recorded_frames_agree` documents that exact mistake being made about `claude-welcome`.

## The corpus

| fixture | bytes | grid | what it carries |
| --- | --- | --- | --- |
| `claude-welcome` | 6 632 | 120x40 | Claude Code's startup frame, captured before this manifest format existed, so its single part keeps its original name |
| `vim-open` | 2 210 | 100x30 | vim in visual-line mode: `DECSTBM`, `ED 2`, `SGR 48;5;248` selection, status line |
| `vim-resize` | 7 840 | 100x30 → 64x20 → 110x34 | a wrapped scrollback, then vim, then two resizes, then `:q!` back to it |
| `nvim-open` | 6 992 | 100x30 | neovim: `DECRQM ?2026/?2027/?2031/?2048`, `DECRQSS`, `XTGETTCAP`, `DA1`, `OSC 11`, reverse-video status |
| `less-page` | 5 046 | 100x30 | less paging forward then to the end; scroll region, `EL`, reverse-video `(END)` |
| `pager-over-history` | 7 022 | 100x30 → 64x24 | the same wrapped scrollback, a pager over it, a resize, then `q` back to the primary screen |
| `screen-status` | 2 114 | 100x30 | GNU screen: `DECSTR`, `CUD 29`, 29 × `CUP 30;1` + LF, reverse-video status |
| `git-diff` | 2 865 | 100x30 | colour diff on the primary screen; two 247-column lines wrap over three rows |
| `git-log-resize` | 10 423 | 100x30 → 60x30 | resize while primary-screen output is **still arriving** |

51 144 bytes in total, streams plus manifests; the streams alone are 48 948, which is the number `pty_corpus` prints under `--nocapture`. Replaying all nine costs about **0.02 s**.

### Codepoints

The README's own rule: record what a capture contains, because a screenshot cannot say
which codepoint drew a line. Every fixture except `claude-welcome` is pure ASCII — the
generated inputs are deliberately plain, so a difference is never a font question.

`claude-welcome` carries:

```
00A0     00B7 ·   2014 —   2026 …   23F8 ⏸   25CF ●   26A0 ⚠   2733 ✳   276F ❯
2500 ─   2502 │   256D ╭   256E ╮   256F ╯   2570 ╰
2588 █   258C ▌   2590 ▐   2598 ▘   259B ▛   259C ▜   259D ▝
```

So the welcome frame is rounded corners plus light rules, and the box-drawing set is
inside `boxdraw`'s `U+2500..U+259F`, which `Atlas::index_for_in` intercepts **before** it
resolves anything against the font. That rules out a missing codepoint as the reason the
border went missing — the cause was `detect`'s suppression, now removed (#62).

## Re-recording

`sh capture-corpus.sh`. It builds every input it depends on rather than borrowing one from
the machine: a fixed 200-line text file, a fixed 60-line file of 245-column lines, a fixed
scratch git repository with nine commits, and a fixed short `$HOME` at
`/private/tmp/mt-corpus-home`.

Three rules that cost real time to learn:

1. **A real tty, not a pipe.** Most TUIs detect a pipe and print plain text instead of
   drawing. `script(1)` is not a substitute either: it takes the window size from *its*
   controlling terminal, which is absent in a headless session, and it gives no way to
   deliver a mid-stream `SIGWINCH`.
2. **Edit only by equal-length substitution.** The stream is replayed into a grid, so
   changing the byte count moves a box's right edge and quietly invalidates every
   assertion made against it. `claude-welcome` contained the developer's home path and
   account email; both were replaced with same-length stand-ins (`/Users/user`,
   `tester@example.invalid`).
3. **A fixed, short `$HOME` and fixed input paths.** A `mkdtemp` name varies in *length*
   between runs and surfaces in vim's message line and a pager's status line, which is
   rule 2 violated by accident. vim and screen also write into `$HOME` when they run, so
   pointing it at the developer's own is not an option.

## Determinism, measured

Each capture was re-run **20 times, with the command lines in `capture-corpus.sh` exactly
as they ship**, and the byte streams compared. Every run's part sizes match the files in
this directory byte for byte.

| fixture | identical runs |
| --- | --- |
| `vim-open`, `vim-resize`, `nvim-open`, `less-page`, `pager-over-history`, `screen-status`, `git-diff` | **20 / 20** |
| `git-log-resize` | **17 / 20** — same 10 193 bytes every time, but the *split point* moved: 7 286 + 2 907 in seventeen runs, 6 774 + 3 419 in two, 7 798 + 2 395 in one |

Worth checking rather than assuming: `vim-open` depends on keystroke timing, and both
`vim-resize` and `pager-over-history` run two programs composed by a shell
(`sh -c "git diff; exec vim"`) with the resize placed after the pager is expected to have
painted. That is the shape where a flake would be natural. There isn't one.

`git-log-resize` is the exception by construction: it is timed against a paced reader,
which is what puts the resize *inside* git's output rather than after it, so where the
stream is cut is a race and the total is not. The majority split is what ships, and a
re-record may legitimately land the boundary elsewhere.

## Known limit: nothing answers the queries

The recorder is a bare pty. It does not reply to `DA1`, `DECRQM`, `DECRQSS`, `XTGETTCAP`
or `OSC 11`, so `nvim-open` records neovim's **timeout** path: it asked about synchronised
output, kitty keyboard and the background colour, got nothing, and drew for a terminal
that admits to none of them. The bytes are real bytes a real neovim emitted and are valid
VT input, but they are not what neovim would emit against `mt-core`, which answers all
five. Reproducing that needs the model in the capture loop; it is not there yet.
