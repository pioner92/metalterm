# D013 — DECSCNM opaque-feed cost policy

Status: **PROPOSED; explicit user decision required before any S014 recovery or
new sample**.

## Decision boundary

DECSCNM `?5h/?5l` remains a required parity capability for visual-bell users.
S014/S014P proved exact state, query, reset, inverse/default provenance, cursor
and core hot-path semantics. S014G then reduced reversed default-background
geometry to one safe feed-covering primitive, but six of ten final processes
and all five balanced A/B final processes exceeded the immutable every-process
`+5%` on/off real-Metal limit. S014H found no newer renderer primitive or
bounded source cause.

The conflict is physical: mode off culls transparent default backgrounds before
rasterization, while exact mode on must write opaque swapped-default pixels
across the visible feed. A full-attachment clear cannot distinguish the feed
from chrome/padding, and a scissored quad is the already measured minimal
coverage class. Retrying, filtering, padding or proposing another numerical
limit would not resolve this evidence.

## Curator recommendation

Keep DECSCNM in the required product profile and explicitly accept only the
proven real-Metal opaque-feed cost as an inherent semantic cost. If accepted,
open one fresh recovery that reconstructs the accepted semantics, S014P core
work and the minimal safe renderer shape on current master. It must still pass:

- exact whole/byte/chunked Ghostty semantics, malformed/recovery, default and
  explicit colours, inverse provenance, erase/scroll/reflow, cursor and
  primary/alternate lifecycle;
- debug/release focused and full gates plus post-merge gates;
- unchanged core and renderer mode-off CPU, zero-allocation, requested-byte,
  cold/steady/peak RSS, layout, scaling, binary and metallib ceilings;
- exact composition for folds, reflow, animation, cursor, chrome and padding.

The prior candidates and samples remain attribution-only. The fresh recovery
does not rerun or reinterpret the failed real-Metal on/off acceptance family;
this decision, if accepted, is the explicit product-policy disposition of that
single gate. No other capability or performance budget changes.

## Alternatives

1. Keep the every-process `+5%` real-Metal gate authoritative. S014 remains
   BLOCKED and DECSCNM cannot be integrated under the current architecture.
2. Remove DECSCNM from the required product profile. The parity program can
   close this lane, but visual-bell mode compatibility is intentionally absent.

The curator recommends the first section's policy exception, not removal of the
capability and not another measurement attempt. Until the user explicitly
accepts one option, D013 remains PROPOSED and the lane stays read-only.
