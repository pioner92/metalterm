# D015 — Keyboard guarded debug bounds edge

Status: **ACCEPTED by explicit user approval on 2026-08-30, before S070V was
claimed and before any candidate, binary batch or numerical sample**.

## Decision boundary

S070U compared the exact rejected S070Q/R/S/T candidates and reconciled the
complete S070Q-to-S070T release route delta with zero arithmetic residual. The
only demonstrated safe compact native lookup is an explicit guard followed by
`NATIVE_KEYS[index]`. On the pinned Rust `1.96.0` / LLVM `22.1.6` debug build,
that safe indexed load retains one cold `core::panicking::panic_bounds_check`
edge even though the preceding guard proves `index < NATIVE_KEYS.len()`.

Eliminating that debug edge in safe Rust with a literal 128-arm selection makes
release emit a `1,456 B / 364 instruction` fanout. The complete S070T route then
becomes `5,044 B / 1,261 instructions` against immutable `4,612 B / 1,153`
ceilings. S070R's indexed route is `3,980 B / 995 instructions`, but its old
candidate is rejected and fails other source-contract items; it is attribution
only.

## Recommended decision

Permit one future fresh keyboard recovery to retain exactly one cold debug-only
`core::panicking::panic_bounds_check` edge inside private `native_key`, subject
to all of these conjunctive conditions:

1. the source first proves `index < NATIVE_KEYS.len()` and returns
   `NATIVE_KEYS[0]` for every out-of-range native input;
2. the edge is emitted only by the subsequent safe Rust `NATIVE_KEYS[index]`
   load; unsafe indexing, generated selection, duplicate tables and manual
   pointer arithmetic remain forbidden;
3. complete debug inspection finds exactly this one bounds edge in
   `native_key`; every other forbidden debug call, validation call, table copy,
   event transfer, Option lowering, Unicode helper and overflow edge remains
   absent under the S070T source contract;
4. complete release inspection contains zero bounds/validation/forbidden calls
   and still satisfies `encode_with_keyboard <=4,612 B / <=1,153 instructions`;
5. all nine S070T source items, exact default bytes, functional/layout/oracle
   gates, strict clippy, both D012 binary batches and all D011
   CPU/allocation/RSS/scaling gates remain unchanged.

If accepted, this authorizes only a fresh S070V claim from a new immutable
master base. It does not accept any S070Q/R/S/T production, binary or sample,
and it does not authorize a numerical window before functional, static and both
binary batches pass.

## Why this is recommended

The permitted edge is debug-only, cold and unreachable for the guarded load;
the implementation remains ordinary safe Rust. Release code, shipped behavior,
memory, binary and performance ceilings are not relaxed. This is narrower and
more reproducible than changing the pinned compiler solely to influence one
unoptimized proof, and it avoids unsafe or placement manipulation.

## Alternatives

1. Keep the current zero-bounds-edge debug policy. Keyboard/paste and its four
   descendants remain required but BLOCKED until a new compiler or source
   lowering removes the edge without expanding release code.
2. Approve a separate pinned Rust/toolchain change, re-freeze all static and
   binary evidence on that toolchain, and rerun the entire keyboard recovery.
   This has a much larger validation surface and is not currently recommended.
3. Remove keyboard/paste from the required product profile. This excludes
   S070–S073 and S093 and is not recommended.

The user explicitly accepted the recommended decision on 2026-08-30. This
authorizes one fresh S070V recovery under the five conjunctive conditions
above. It does not accept any earlier production, binary or sample and does not
authorize a retained numerical window before curator review of functional,
static and two-batch D012 evidence.
