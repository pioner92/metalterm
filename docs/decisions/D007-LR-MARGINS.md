# D007 — Defer horizontal margins without a named consumer

Status: ACCEPTED

## Decision

Do not implement DECLRMM/DECSLRM in the required P0/P1 parity program until a
named real consumer requires it. Remove S030–S033 from the mandatory roadmap
and retain their cards only as deferred design history.

Mode 69 remains deliberately unsupported: MetalTerm must not advertise
horizontal margins through terminfo or device attributes, DECSET/DECRQM must
not claim working semantics, and S016 must assert the unsupported status
explicitly. The existing `CSI s` save-cursor interpretation remains
unambiguous while DECLRMM is unsupported.

## Evidence and rationale

- MetalTerm does not advertise horizontal margins. The core explicitly records
  that there are no left/right margins and refuses DECSLRM state reporting.
- No named current product consumer requires the capability. A consumer that
  enables margins only after terminal advertisement is unaffected while the
  capability remains unadvertised.
- Full support would put rectangular-region checks into shared editing,
  scrolling, tab and reflow paths. That cost and regression surface are not
  justified without a product use case.

## Review trigger

Reopen only for a reproducible application/configuration that requires
DECLRMM/DECSLRM despite truthful non-advertisement, or for an explicit product
decision to advertise the capability. Upstream table presence or a conformance
test alone is insufficient.
