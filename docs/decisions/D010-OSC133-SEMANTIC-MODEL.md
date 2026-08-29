# D010 — OSC 133 wire/anchor parity with product-owned semantic zones

Status: ACCEPTED

## Scope

This decision applies to S090R2, the fresh recovery of OSC 133
shell-integration parity after S090, S090E and the retained S090R attribution
branch. It is accepted before the new candidate and before any retained
performance sample.

## Accepted decision

MetalTerm must match the publicly observable pinned-Ghostty OSC 133 wire and
row-anchor contract without adding a second per-cell semantic metadata model:

1. Recognize exact `A`, `B`, `C`, `D`, `I`, `L`, `N` and `P` actions under the
   S090E framing, malformed, option and recovery rules. Fused or unknown
   actions remain ignored.
2. Match cursor and fresh-row behavior: `A`, `N` and `L` move to a fresh row
   when received away from column zero; `A` and `N` establish prompt anchors,
   while `L` does not.
3. Represent `P;k=i/r` as an initial prompt anchor and `P;k=c/s` as a
   continuation anchor. A newline while ordinary `B` input is active produces
   a continuation row. `I` input ends at the next line boundary, after which
   output semantics resume.
4. Keep `SemanticTracker` and bounded `CommandBlock` history authoritative for
   product command blocks, dock metadata, status and timing. Existing product
   parsing of `D` exit status is preserved. Key/value fields absent from the
   pinned public API are not manufactured as equality evidence.
5. Do not add Ghostty's per-cell semantic-content storage. Its retrospective
   `I` repaint of already written cells is an irreducible representation
   difference: S090E remains evidence for that behavior, while S090R2 equality
   is asserted for wire parsing, cursor movement, row prompt kind, lifecycle,
   reset and reflow anchors. Product interval semantics must remain coherent
   and covered by focused tests.
6. Reuse the integrated S011R RIS reset and S020F reflow remapping. No duplicate
   reset path, grid scan, history scan or marker store may be introduced.

## Storage and performance constraints

- `SemanticTracker`, `CommandBlock`, `SemanticPoint`, `RowSemantic`, `TermState`
  and `Term` retain their exact current layouts. A prompt-kind byte may use
  existing `CommandBlock` padding only if the zero-growth gate proves it.
- Existing bounded block retention remains the only persistent OSC 133 store.
  No per-cell/per-row arena, side table, cache or duplicate event history is
  allowed.
- Marker transitions are allocation-free O(1). Reflow may remap existing
  bounded points once inside the existing pass; line-boundary handling may not
  scan the grid or retained history.
- S090's immutable CPU, allocation, RSS, scaling and binary ceilings remain
  unchanged.

## Recovery write scope

S090R2 may write only these production files:

- `crates/mt-core/src/term/osc.rs`;
- `crates/mt-core/src/semantic.rs`;
- `crates/mt-core/src/source.rs`;
- `crates/mt-core/src/term.rs`;
- `crates/mt-core/src/term/state.rs`.

`screen.rs` and `term/esc.rs` remain read-only because current `master` already
contains the required reflow and RIS lifecycle. Any further production path
requires a separate pre-write curator decision.

## Rationale

S090E proved 38 public cases across 815 whole/byte/every-split layouts. It also
proved that Ghostty's cell semantic zones and MetalTerm's richer command-block
model are not isomorphic. Replacing the product model or layering a duplicate
per-cell model would add persistent memory, layout and synchronization costs
for state the shipped renderer does not consume. The accepted boundary closes
the compatibility behavior applications observe through the wire and row
anchors while preserving an explicit, testable representation difference.
