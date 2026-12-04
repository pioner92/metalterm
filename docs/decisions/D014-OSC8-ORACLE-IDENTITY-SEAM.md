# D014 — OSC 8 oracle identity seam

Status: **PROPOSED**

## Context

S091 proved that explicit `id=alpha` and `id=beta` with the same URI produce
identical complete public post-close observations through pinned
`libghostty-vt 0.2.1`. S091A inspected exact released wrapper commit
`46a9d2ac941ed600cf43c5e6299c8dfd1d3a1ef0` and exact authoritative main
`a0b5a46b52005365eb012438deac0c5ff0989b1b`; both remain URI-only. A version
upgrade therefore has no demonstrated identity benefit.

Pinned Ghostty `a887df42c56f6de86c0fe6da9c4eeca37931e083` retains the semantic hyperlink
identity as `PageEntry.id` and copies it across page movement. The page-local
set index is not stable and is forbidden as an oracle identity.

## Proposed decision

Authorize one fresh oracle-only worker to add a versioned caller-buffer C
accessor and safe Rust wrapper to the exact pinned source. The C seam returns an
opaque binary token containing a format version and the exact explicit ID bytes
or implicit counter. It performs no allocation, returns no internal pointer,
uses checked capacity/length handling, preserves arbitrary bytes, and is read
from the same unmutated grid view as the existing URI. The oracle compares
`(identity token, URI)` because Ghostty semantics include both.

The exact ABI, lifetime, error, lifecycle, security, refreeze and stop contract
was specified in the S091A capability proposal (internal working notes, not part of
this repository).

## Authorized scope if accepted

- exact patched pinned Ghostty C header/Zig implementation and
  `libghostty-vt-sys` provenance;
- one safe `libghostty-vt` Rust method and focused binding tests;
- exact oracle manifest/lock provenance needed to consume the patch;
- only the six S091A-named snapshot reader, OSC8/RIS test and corpus paths;
- Zig remains exactly `0.15.2`; no Ghostty version upgrade;
- no Metalterm production OSC 8 implementation in this slice;
- all S091 semantic, CPU, allocation, RSS, layout, binary and scaling budgets
  remain unchanged.

Any additional generated path, toolchain change, dependency upgrade, ambiguous
ownership/lifetime, page-local identity, synthetic identity, corpus weakening
or budget failure stops for curator review.

## Not authorized

This proposal does not authorize a Ghostty version upgrade, production OSC 8
implementation, release-note change, merge, D-OSC8 closure, or replacing
`Unavailable` with URI/empty/encounter-derived identity.

## Exact approval wording

> APPROVE D014 / S091A OPTION 1: authorize a fresh worker to add the oracle-only,
> collision-safe OSC 8 identity accessor to exact released
> `libghostty-vt 0.2.1` / Ghostty
> `a887df42c56f6de86c0fe6da9c4eeca37931e083` using the
> versioned caller-buffer C ABI and safe Rust contract recorded in S091A; pin
> the exact patch revision in `crates/mt-oracle`, update only the approved
> binding, reader, focused tests and named OSC8/RIS corpus evidence, keep Zig
> `0.15.2` and every S091 budget unchanged, and stop on any source, ABI,
> ownership, lifecycle, scope or budget ambiguity. This does not authorize a
> Ghostty version upgrade or Metalterm production OSC 8 implementation.
