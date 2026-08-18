# Manual gates — what `cargo xtask gate` cannot run

**W9.5 and W9.6.** Two of W9's six items are not harnesses and were never going to be: a
`vttest` run, a big-log run, a rapid-drag run and a compatibility sweep are *empirical*, and
each needs a person looking at a screen. This file is the written record the workstream asked
for, and the only thing that closes those two items.

Everything else in W9 is code and lives in the gate:

| item | where it runs |
| --- | --- |
| 9.1 combined stress | `crates/mt-core/tests/stress.rs`, gate step **`stress`**, long pass `cargo xtask stress --combined` |
| 9.2 memory over time | same file, `sustained_output_does_not_grow_memory_after_warm_up` |
| 9.3 input to display | `crates/mt-core/tests/latency.rs`, gate step **`stress`** |
| 9.4 whole-frame golden | `crates/mt-gpu/tests/golden.rs`, gate step **`render`** |
| **9.5, 9.6** | **this file** |

Before a release, run `cargo xtask gate` first. A manual sweep over a tree whose automated
gate is red measures the red.

---

## 1. The three empirical runs (W9.5)

Record a row per release in §3. **A blank cell is not a pass** — it is a run nobody did, and
the distinction is the whole reason this file exists rather than a habit.

### 1.1 `vttest` — Gate 1

```bash
brew install vttest && vttest
```

Menus 1, 2, 3, 6, 8 and 11 at minimum: cursor movement, screen features, character sets,
terminal reports, insert/delete, and the VT102 features. Note the menu number and the screen
that failed, not "vttest mostly passed".

**What a failure here means, and where it goes.** `vttest` is a capability probe, so a failure
is a row in `audit-correctness/passes/PARITY-ROADMAP.md` §2 — which already ranks the four
`NO` rows a `vttest` run exercises as one batch, so the item has a target rather than an open
question (`PARITY-ROADMAP.md:6.7`). Do not open a new list.

### 1.2 The big-log run — Gate 3

```bash
yes "$(printf 'the quick brown fox jumps over the lazy dog %.0s' {1..4})" | head -2000000
cargo build --release 2>&1 | tee /dev/null     # a real, bursty, SGR-carrying stream
```

Watch for: the window staying responsive to scroll and to ⌘C; the scrollback stopping at its
configured limit; memory settling rather than climbing (Activity Monitor is enough — the
*measured* version of this is 9.2, and this run is the one that would catch what a headless
model cannot).

### 1.3 The rapid-drag run — Gate 9

Resize the window continuously for ~15 seconds with a full screen of text, then with a
full-screen TUI (`htop`, `vim`), then while output is pouring in.

Watch for: no blank frames, no stale rows left behind at the old geometry, the content
staying anchored at the bottom, and the child getting the final size (`stty size` in the
resized window agrees with the grid).

---

## 2. The compatibility sweep (W9.6)

**The program list is not defined here.** It is the production-readiness plan's W9.6 list, and
`PARITY-ROADMAP.md:1.1` has already adopted it as the vocabulary its whole ranking is measured
in — *"whether a program a MetalTerm user actually runs is degraded today"*. A second list in a
second file is the drift this repository has paid for three times; this section records
**runs**, and cites the list.

The list, for reference only: zsh, bash, fish, vim, nvim, tmux, ssh, fzf, ripgrep, cargo, npm,
gh, Claude Code, Codex CLI.

For each program, one pass: start it, do the thing it is for, quit it cleanly. What is being
looked for is not a feature checklist but the four ways a terminal fails a program —

1. **Geometry**: the program's idea of the grid differs from what is drawn (`stty size`,
   `tput lines`, a redraw after a resize).
2. **Input**: a key the program expects does not arrive, or arrives twice (arrows and Home/End
   under `application_cursor`, ⌥ as Meta, bracketed paste, mouse in `tmux` and `nvim`).
3. **Rendition**: colour, bold, italic, underline or the cursor shape is wrong where the
   program set it — including after `reset`.
4. **Exit**: the program leaves the terminal in a state the shell cannot use (alt screen not
   restored, mouse tracking still on, the cursor invisible).

A failure is recorded as a row in §3 with the program, which of the four, and the smallest
reproduction found. **It does not get fixed on the way past** (METHOD §1): it becomes a
backlog row.

---

## 3. The record

One block per release. Copy the template, fill every cell, and leave the ones nobody ran
marked `not run` rather than blank.

```text
## <version> — <date> — <machine, macOS version>

vttest        menus 1,2,3,6,8,11 : ____   notes:
big log       2 M lines          : ____   notes:
rapid drag    text / TUI / live  : ____   notes:

zsh ____  bash ____  fish ____  vim ____  nvim ____  tmux ____  ssh ____
fzf ____  ripgrep ____  cargo ____  npm ____  gh ____  Claude Code ____  Codex CLI ____

rows filed:
```

**No release has been recorded yet.** This file was created by session R9d on 2026-08-18 with
the checklist and no runs — writing down a sweep nobody performed is exactly the failure
METHOD §10 names, so the first block is the first person to actually do it.
