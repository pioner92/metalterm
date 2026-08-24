# D008 — Defer DEC protected cells without a named consumer

Status: ACCEPTED

## Decision

Do not implement DEC/ISO protected-cell and selective-erase semantics in the
required P0/P1 parity program until a named real consumer requires them.
S040–S042 move to an optional deferred lane; S043 and S044 are removed from the
program.

MetalTerm must remain truthful while unsupported: DECSED/DECSEL are not aliased
to ordinary erase, DECSCA does not create a false partial capability, and DA1
continues to omit selective-erase parameter 6. S016/DA tests retain negative
assertions where applicable.

## Evidence and rationale

- No named current product consumer requires DECSCA/DECSED/DECSEL.
- Full support requires per-cell or side-table state across history and reflow,
  increasing memory and touching the resize/scrollback hot path.
- Current DA1 `CSI ? 62 ; 22 c` already omits parameter 6 and therefore
  truthfully describes the missing capability.

## Review trigger

Reopen only for a reproducible application/configuration that requires
protected cells, or an explicit product decision to advertise DA1 parameter 6.
Any implementation must then include storage, erase, reflow/history lifecycle
and truthful reporting as one complete capability.
