# D004 — Mode 2027 constructor default and product profile

Status: PROPOSED

## Decision required

Choose separately:

1. the observable default of a freshly constructed standalone `mt-core`
   terminal, before any input or mode-setting sequence;
2. whether MetalTerm's application/session profile explicitly enables mode
   2027 after construction.

The pinned `libghostty-vt` constructor leaves mode 2027 reset. Its application
layer may enable the mode, so app policy is not evidence for library default.

## Required evidence

S001/S002 must provide constructor-default snapshots and DECRQM probes that do
not force mode 2027, plus separate profile-explicit cases. Before S013 is
claimed, the curator records one accepted policy: match the library default and
enable explicitly in the host profile, or retain a documented standalone-core
divergence with its compatibility rationale. A shared fixture that silently
sets `?2027h` is not admissible evidence.
