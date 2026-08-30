# D012 — Keyboard core binary budget on the pinned toolchain

Status: **ACCEPTED by explicit user approval on 2026-08-30, before S070J was
claimed and before any new candidate or sample**.

## Decision boundary

The required keyboard foundation unlocks S071, S072, S073 and S093. Fresh
recoveries S070F through S070I established exact integrated semantics and
layouts and reduced all executable costs under their immutable ceilings. The
best fresh current-toolchain result, S070I Batch 1, is:

| Metric | Delta | Existing ceiling | Residual |
|---|---:|---:|---:|
| mt-core total | +31,424 B | +24,576 B | +6,848 B |
| mt-core `lib.rmeta` | +26,120 B | +20,480 B | +5,640 B |
| mt-core object | +5,104 B | +8,192 B | PASS |
| mt-shell total | +12,096 B | +24,576 B | PASS |
| shipped app | -64 B | +24,576 B | PASS |

Every functional/layout/oracle gate passed. No Batch 2 or numerical sample ran.
Successive exact source causes reduced core total from S070F `+87,792 B` to
S070G `+65,760 B`, S070H `+32,928 B`, and S070I `+31,424 B`. The residual is
the required exported core event-model metadata on the pinned Rust toolchain;
there is no new bounded source correction to authorize.

## Recommended decision

Accept a future-only bounded budget for one fresh S070J reconstruction:

- mt-core total `F-B <= +32,768 B`;
- mt-core `lib.rmeta <= +28,672 B` (28 KiB);
- mt-core objects remain `<= +8,192 B`;
- mt-shell and shipped app remain `<= +24,576 B`;
- every semantic, layout, allocation, CPU, RSS and scaling ceiling remains
  unchanged.

The old S070I candidate and Batch 1 do not become acceptance evidence. After
approval, S070J must reconstruct from a fresh exact master, pass two complete
binary batches under these predeclared ceilings, then pass the already accepted
D011 pre-screen/full numerical and later/post-merge gates. Thresholds cannot be
changed again after its first sample.

This is recommended because it adds at most 8 KiB to the existing core-total
allowance while retaining the shipped app and executable-object limits, and it
unlocks four required descendants without weakening behavior or performance.

## Alternatives

1. Keep the existing binary ceilings. The keyboard root and its four
   descendants remain required but BLOCKED; work may continue on independent
   lanes, but the full parity program cannot finish without a later new cause
   or approved toolchain change.
2. Explicitly remove keyboard/paste from the required product profile. This
   would also exclude S071/S072/S073/S093 and is not recommended.

The user explicitly accepted D012 on 2026-08-30. This authorizes one fresh
S070J recovery under the recommended future-only ceilings. It does not accept
any earlier candidate or sample and does not change any non-binary gate.
