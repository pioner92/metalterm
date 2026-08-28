# D004 — Mode 2027 constructor default and product profile

Status: ACCEPTED

## Decision

MetalTerm product policy is fixed: every shipped session explicitly enables
mode 2027 during initialization, before any PTY/user bytes can be processed.
This must not depend on the standalone constructor default.

The observable default of a freshly constructed standalone `mt-core` terminal
must match pinned `libghostty-vt`: mode 2027 is reset before any input. Every
shipped MetalTerm session separately and explicitly enables 2027 during
initialization before any PTY/user bytes can be processed. The host profile is
therefore independent from the reusable library constructor default.

The pinned `libghostty-vt` constructor leaves mode 2027 reset. Its application
layer may enable the mode, so app policy is not evidence for library default.

## Evidence and implementation gate

S001/S002 provide constructor-default snapshots and DECRQM probes without
forcing mode 2027, plus separate explicit set/reset cases. S013 implements the
split and must prove the shipped host enablement happens before input. A shared
fixture that silently sets `?2027h` is not admissible evidence. Because the
change affects constructor/session hot paths, S013 also carries the mandatory
numerical performance/RAM contract.
