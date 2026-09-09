# Nushell integration

Verified on macOS with Nu 0.115.1 (`/opt/homebrew/bin/nu`), 2026-09-09.
Set **Settings → Shell → Command** to the absolute path of `nu`. No wrapper or
changes to the user's Nu configuration are required.

## Behavior and boundaries

- Nu runs as a login shell. A configured `shell.startup_command` is passed as one
  native `--execute` argument, after `config.nu` and `login.nu`, before the first
  prompt. Its definitions and environment changes survive into the interactive
  session; it is not typed into the PTY and does not enter history.
- Nu supplies OSC 2/7/133, Reedline editing, bracketed paste and optional Kitty
  keyboard support itself. Native prompt clicks use Nu's advertised SGR click
  events. Metalterm's separate Input Dock editor remains a zsh feature; Nu keeps
  its native prompt with either value of `shell.input_dock`.
- Repeated OSC 133 A/B redraws at the same origin retain the pending command's ID
  and do not consume command-history capacity. A repaint refreshes the input
  boundary and click capability; an executed/completed command or a moved prompt
  still starts a new block.
- File paste and drag/drop select quoting from the **current foreground process**,
  including Nu nested inside zsh. Images use the same quoting after materialization.
  Nu gets plain double-quoted strings with escaped backslashes, quotes and control
  characters; `$`-prefixed interpolation strings are never generated. Fish gets
  its own control-character syntax. Bash/zsh retain the existing encoding.
- Paths are inserted as arguments at an **unquoted argument boundary**. Insertion
  inside an existing quoted string is not a shell-parser-aware operation. With an
  unknown foreground editor, including SSH/tmux, use the common single-quoted
  spelling; refuse the entire list for apostrophes, exclamation marks, control
  characters, doubled backslashes or a trailing backslash. Fish interprets the
  last two even inside [single quotes](https://fishshell.com/docs/4.1/language.html#quotes), unlike Nu/bash/zsh; isolated internal
  backslashes remain portable. Remote shell syntax is not inferred from the local login shell.
- Plain text paste, clipboard priority, panel/search text and image-file ownership
  retain their previous behavior. A refused image path deletes the temporary file.

## Affected paths and invariants

| Path | Invariant | Coverage |
| --- | --- | --- |
| Settings → spawn plan → `execve` | One settings snapshot; Nu startup is one literal argv value; all allocations precede fork; NUL fails before fork | `pty::tests::nushell_startup_argv_is_optional_literal_and_rejects_nul_before_fork` |
| Startup capability and warning | Every promised shell has an execution route; Nu does not get a zsh dock or rc wrapper | `every_shell_the_row_promises_has_a_startup_execution_route`, settings tests, input-surface plan tests |
| Real Nu login/startup | Config/login ordering, persistence of definitions/env, exactly once, no history pollution | `mt-core/tests/nushell.rs` |
| Nu PTY/editor | Command status, cwd, multiline paste waits for Enter, Kitty negotiation, Unicode after resize, nested shell identity | `mt-core/tests/nushell.rs`, existing native-click PTY test |
| OSC 133 → history, clicks, command effects | Redraw retains ID/capacity; refreshes prompt width and capability; C commits exactly once; D/new origin remain boundaries | SemanticTracker tests, real Nu edit/submit test |
| File and image insertion | Exact argv bytes; no expression evaluation from filenames; no raw control bytes; atomic list refusal; no orphan image | Real-shell roundtrips in `keys/tests.rs`, pasteboard tests |
| Paste cost | Paste-time shell lookup only on actual file/image insertion, once per list; no lookup for text; no per-path temporary encoding buffer | Lazy-query and allocation tests |
| AppKit resize | Stable input survives shrink/grow; model and PTY grids agree; right prompt disappears when it no longer fits | Eight default cases in `nushell_e2e`, including pending redraws and rapid resize bursts |
| Query backpressure | A retained CPR retries without new child output, exactly once and in order | `a_resize_cursor_reply_retries_after_backpressure_without_new_output` |
| Deferred font/chrome geometry | Pixel changes survive pending native paint even when the row/column count stays unchanged | `native_resize_retains_same_grid_cell_metric_changes` |

No new dependency, thread or timer was introduced. Native resize uses one inline
optional renderer state (32 bytes: `Renderer` 10,008 → 10,040 bytes), with no heap
allocation to coordinate the transition. View ivars measure 10,592 bytes, below
the unchanged 10,840-byte limit.
`Session` and `Term` gain no retained fields. Ordinary parsing still uses the existing
uninterrupted VTE fast path; the boundary-aware path runs only during a Nu resize.
The encoder allocation test remains zero with a preallocated output buffer.
The semantic fix reuses the existing last block in O(1). Before it, entering
`echo 'BLOCK_PROBE'` increased the number of blocks from 4 to 22.

## Resize synchronization

The original race is reproduced by leaving a batch of Reedline redraws unread,
then shrinking the grid. Those bytes still contain `CSI 32;1 H` and right-prompt
moves to column 131. Interpreting them immediately on a 69×16 grid duplicated
prompts in both Metalterm and pinned Ghostty `a887df42` / libghostty-vt 0.2.1.

For an active Nu prompt advertising native click events, Metalterm now sends the
PTY size first and parses queued redraws on the old grid until Nu queries the
cursor. It applies reflow before answering that query and before parsing the
remaining packet. Reflow maps are consumed at that exact boundary to update
selection and search. New geometry reports follow the resize. Prompt clicks are
rejected until the transition ends, including stale mouse-down witnesses. Repeated window
sizes are coalesced until the next visible input repaint: Reedline uses two cursor
queries during resize, so the second must not be mistaken for a new transition.

Command execution, alternate-screen entry and reset end the pending prompt path.
A one-second fallback on the existing model pump prevents a silent editor from
leaving geometry pending indefinitely; closing or replacing the session clears it.
The workaround depends on Nu's native protocol; disabling its shell integration
uses the ordinary terminal resize path. It is not a general VT acknowledgement
protocol and is not activated for other foreground programs.

Resize also retires deletion candidates that reference the old cell allocation,
and gives the new zeroed per-cell marks a distinct batch generation. The stress
case previously exposed an out-of-bounds panic caught at the Objective-C boundary.
The AppKit harness now counts caught panics as failures.

The paired real-output probe retains an explicit negative control:

- Immediate model resize: both engines go from **2 to 27 prompts**.
- Cursor-query synchronization: both engines retain **2 prompts**.
- Both cases include **48 old-grid cursor moves in 4,442 bytes**.

This compares VT engines using the same PTY output, not full Ghostty app scheduling.
All eight AppKit cases now run by default, including rapid resize bursts and Enter
while a resize is outstanding.

Review additionally reproduced and fixed three defects, with failing-before and
passing-after regressions at `/private/tmp/metalterm-nu-review.17Jf8g`:

- A full input queue retained a cursor reply, but a silent child never triggered
  another send. The idle pump now also checks retained replies, so freeing writer
  capacity resumes the query without requiring more PTY output.
- A font change during native repaint could leave the grid count unchanged and
  lose the updated cell pixels. Direct deferred resize requests now preserve the
  existing pending flag until the post-paint flush.
- Unknown-shell quoting accepted trailing/doubled backslashes that fish consumes
  inside single quotes. These ambiguous lists now fail atomically; known-shell
  encoding still roundtrips those names exactly.

These corrections add no retained fields, allocations or worker threads. The idle
pump adds one empty-reply check; deferred geometry reuses the existing pending bit.

```sh
rtk cargo test -p mt-shell --test nushell_e2e
nu_probe_path=$(rtk proxy crates/mt-oracle/tools/ghostty-toolchain.sh --print-path)
rtk proxy env PATH="$nu_probe_path:$PATH" cargo test --manifest-path crates/mt-oracle/Cargo.toml \
  --features ghostty --test nushell_resize_probe -- --nocapture
```

## Validation

```sh
rtk cargo test -p mt-shell --lib --test nushell_e2e -- --test-threads=1 --nocapture
rtk cargo test -p mt-core --lib --test nushell -- --test-threads=1 --nocapture
rtk cargo test -p mt-gpu --lib -- --test-threads=1
rtk cargo test -p mt-gpu --test seam
rtk cargo fmt --all -- --check
```

Full library regressions passed: **853 core + the real Nu PTY test**, **728 GPU +
the seam test**, and **369 shell + all eight Nu/AppKit cases**. The final pointer
guard and timeout/selection regressions are included. The 18 zsh AppKit click/selection cases and the ten
gate-parser tests passed. No missing-capability skips were reported. Three core,
ten GPU and three shell pre-existing ignored measurements remain separate.
Clippy reports the two existing warnings in `statusbar.rs` and `view/tests.rs`;
`-D warnings` is not green. Format checks passed.

Current review logs are retained at `/private/tmp/metalterm-nu-review.17Jf8g`;
the preceding full validation remains at `/private/tmp/metalterm-nu-resize-final-lao61b2t`.
The paired Ghostty replay includes a required query acknowledgement and an explicit
failing-behavior control; it does not pass by leaving the model at its original size.

## Measurement checks

Frame-gate samples are retained before acceptance, including the first failure.
Input samples and complete tab-latency samples likewise survive budget failures.
The input gate records the display-link rate and rejects a non-60-Hz workload;
merely requesting the slowest monitor was not sufficient in one live run.
The long-interval parser matches literal `t+`; its previous regular expression
could undercount hitches. The startup observer brackets an absent-window query
from its start, so a slow query cannot understate uncertainty. Five headless frame
regressions, two latency-gate tests covering six success/failure cases, and the
observer self-test pass; all are registered in CI.
Remote CI was not run in this session.

```sh
rtk proxy python3 scripts/test-frame-pacing.py
rtk proxy python3 scripts/test-latency-gates.py
rtk proxy zsh scripts/benchmark-terminals.sh --self-test
```

## Production performance

A fresh universal bundle is measured with the unchanged same-host contract:

```sh
rtk cargo xtask bundle --release
capture_dir=$(mktemp -d /private/tmp/metalterm-perf-candidate.XXXXXX)
rtk proxy scripts/capture-performance-baseline.sh \
  --bundle dist/Metalterm.app --output "$capture_dir" --label candidate \
  --input-binary dist/Metalterm.app/Contents/MacOS/metalterm --source-probes
rtk proxy scripts/check-performance-contract.sh "$capture_dir/summary.tsv"
```

The current production capture is at
`/private/tmp/metalterm-nu-review.17Jf8g/performance`. It **stopped at the input gate**:
the link requested and delivered 120 Hz despite the 60 Hz monitor-placement request,
and 498 redundant frames exceeded the 450-frame limit. The original report remains
in `capture.log`; this is not a completed or passing full contract.
`summary-partial.tsv` and `contract-partial.log` explicitly retain missing stages.

After hardening input/tab evidence retention, the same binary's focused input
rerun selected 60 Hz and passed; tab and parser gates were run separately because
the full capture had stopped before them. Their samples live in `followup/` and
their logs alongside the capture log. These are supplemental results, not a
replacement for the failed full capture. The cause of the intermittent monitor
selection remains unproven. No threshold or workload was relaxed.

| Metric | Observed | Target | Limit | Result |
| --- | --- | --- | --- | --- |
| Reported startup p50/p90, ms | 296.979 / 311.742 | 281.662 / 296.777 | 310 / 330 | Margin; observer precision still fails |
| Observer uncertainty p90, ms | 26.469 | 1.435 | 5 | **FAIL** |
| PTY 10k-line write p50, ms | 102.0 | 68.9 | 75 | **FAIL** |
| PTY 10k-line write p90, ms | 143.2 | 70.0 | 78 | **FAIL** |
| Idle / 10k-line RSS, MiB | 105.4 / 119.0 | 104 / 118 | 112 / 127 | Margin |
| 20-tab family footprint, MiB | 718.353 | 698.556 | 785 | Margin |
| Initial input redundant frames, at 120 Hz | 498 | 300 | 450 | **FAIL; wrong display rate** |
| Supplemental 60 Hz input p50/p95/p99, ms | 59.719 / 67.043 / 67.616 | 60.185 / 66.576 / 67.169 | 90 / 95 / 100 | Target / margin / margin |
| Supplemental tab first frame p90, ms | 38.759 | 38.972 | 50 | Target |
| Supplemental parser whole/chunked, MB/s | 176.3 / 181.8 | 195.7 / 194.1 | 160 minimum | Margin |
| Supplemental parser allocations / requested MiB | 9034 / 5.8 | 9034 / 5.8 | 9034 / 6.0 | Target |

Frame pacing passed **5/5 runs**, at 60 Hz with zero long intervals and unchanged
CPU/GPU, upload, draw and parsing limits. All tab-count and Settings memory checks
passed their limits. Two descendants disappeared between process enumeration and
the tab footprint query; those warnings remain in the capture log, so family
totals describe the processes the snapshot could inspect. Margin means within
the acceptance limit, not at the target.
Earlier failed frame samples remain retained; the fresh result does not erase them.

The measured universal production executable (no Agent Bridge) has SHA-256
`3a2a25ad5814cdc78d8584fc343203cb8a8e0e9c67b866e70fe17ee7deb050a8`.
The bundle occupies 15.035 MiB (the core summary rounds it to 15.0), against a
14.4 MiB target and 15.5 MiB limit. Host: Apple M3 Max, macOS 26.6.2 (25G83).
The preceding seven-run C `forkpty`/`read` control used the
same zsh producer and Perl timestamps, read all 980,000 bytes on every run and
measured median **102.914 ms** (97.304–123.685 ms). Its source and all samples are
retained as `pty-drain.c` and `pty-control-final.json` in
`/private/tmp/metalterm-nu-resize-final-lao61b2t`.
This reproduces the PTY cost without the application's reader queue, parser or GPU;
it supports investigating the host/producer before changing application scheduling.
It does not turn the failed application contract into a pass.

Functional resize acceptance is closed by the tests above. Overall performance
acceptance and merge readiness remain open: startup-observer precision and PTY
throughput still fail, and the new full capture stopped on a wrong-rate input run.

### Earlier controls (before the resize fix)

These historical measurements are not results for the current binary:

| Metric | Clean `e48fd36d` | Earlier startup/paste/semantic fixes |
| --- | --- | --- |
| Startup p50/p90, ms | 317.026/330.309 | 318.508/349.147 |
| Observer uncertainty p90, ms | 21.823 | 25.831 |
| PTY write p50/p90, ms | 101.6/110.8 | 101.7/108.0 |
| Idle/10k RSS, MiB | 105.2/119.0 | 105.3/119.3 |
| Frame gate | 5/5 passed | Run 5 failed, GPU max 1.797 ms |

Raw controls: `/private/tmp/metalterm-nu-base-performance-hb3mmr9c` and
`/private/tmp/metalterm-nu-final-performance-ltn4w51y`. The clean control used the
same Rust 1.97.1 universal build; its temporary worktree was removed after capture.
Sequential host measurements do not establish causality for timing differences.

Further diagnostic sources and raw data at `/private/tmp/mt-nu-blockers-n1_29wwd`
showed the same 980,000-byte producer taking median 103.793 ms through a minimal C
PTY reader without Metalterm. Yielding and QoS changes did not improve it; a 100 μs
batching delay worsened it. No such scheduling changes were applied. WindowServer
queries also exhibited multi-millisecond delays. These controls help attribution;
they neither excuse failed limits nor prove an absolute platform throughput floor.
