# D009 — S011 recovery PTY gate attribution

Status: ACCEPTED

## Scope

This decision applies only to the S011R recovery of full RIS reset and only to
the existing integration test
`paste_edit_line::a_paste_reports_the_edit_line_before_the_next_keystroke`.
It is not a general permission to retry or ignore failing tests.

## Accepted decision

The exact timeout class `the line editor never came back to an empty buffer`
may be classified as transient host/PTY scheduling interference when all of the
following conditions were frozen before the candidate full-suite run:

1. S011R does not modify `crates/mt-core/src/pty.rs`,
   `crates/mt-core/src/editline.rs`, `crates/mt-core/src/shell_integration.zsh`
   or `crates/mt-core/tests/paste_edit_line.rs`; their Git blobs are identical
   in the immutable baseline and candidate.
2. All new/modified S011R focused tests, the focused pinned-Ghostty corpus and
   the complete numerical contract pass first.
3. The candidate full suite is invoked once. A different failing test,
   assertion or process result blocks immediately.
4. After the exact named timeout, the same full-suite command is invoked once
   on a fresh equal-environment baseline checkout. If the exact timeout
   reproduces there, normal inherited-failure attribution applies.
5. If the baseline full suite passes, a predeclared balanced diagnostic runs
   twelve isolated baseline and twelve isolated candidate invocations in
   alternating `B,F,F,B` order. Every one of the 24 invocations must pass. Any
   candidate or baseline failure, changed panic class, missing test identity or
   infrastructure error blocks.

When conditions 1–5 hold, the original candidate timeout is recorded as
`TRANSIENT_EXTERNAL` and later gates may continue without rerunning the failed
candidate full-suite command. The failed log and all diagnostic outputs remain
preserved.

## Rationale

The rejected S011 wave passed its complete semantic, binary, CPU, allocation,
layout, scaling and RSS contracts. Its only later-gate failure was this exact
timeout; the immutable baseline full suite passed and the subsequent balanced
diagnostic passed all 12 baseline and 12 candidate invocations. The former rule
could classify only a baseline reproduction as inherited, so it rejected a
one-off timeout even after bounded evidence showed no stable candidate effect.

This decision is made before S011R creates a candidate or collects a new sample.
It adds a fail-closed classification for the already identified external PTY
seam; it does not weaken semantic, performance, memory, binary or ordinary
integration gates.

