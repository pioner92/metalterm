# D004 — Mode 2027 constructor default and product profile

Status: PROPOSED

## Decision required

MetalTerm product policy is fixed: every shipped session explicitly enables
mode 2027 during initialization, before any PTY/user bytes can be processed.
This must not depend on the standalone constructor default.

The remaining decision is to choose separately:

1. the observable default of a freshly constructed standalone `mt-core`
   terminal, before any input or mode-setting sequence;
2. how that mandatory application/session enablement is represented and tested.

The pinned `libghostty-vt` constructor leaves mode 2027 reset. Its application
layer may enable the mode, so app policy is not evidence for library default.

## Required evidence

S001/S002 must provide constructor-default snapshots and DECRQM probes that do
not force mode 2027, plus separate profile-explicit cases. Before S013 is
claimed, the curator records one accepted standalone policy: match the library
default or retain a documented standalone-core divergence with its
compatibility rationale. In both cases the shipped host profile explicitly
enables 2027 and has an integration test proving this happens before input. A
shared fixture that silently sets `?2027h` is not admissible evidence.
