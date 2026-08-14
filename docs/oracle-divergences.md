# Oracle divergences

Findings from `crates/mt-core/tests/oracle.rs`, the differential oracle comparing
`mt_core::Term` against `rio-vt`'s `Crosswords` on identical bytes. One line per divergence:
byte sequence, coordinate, what each side produced, verdict. Task 9 (fuzz corpus) and Task 11
(recorded frames, resize, final verdict) append to this file; they do not replace it.

Reported here, not a divergence: `grids_match("e\u{0301}".as_bytes(), 20, 6)` (a lone
combining accent) **agrees** on both sides — row 0 col 0 is `"e\u{0301}"` on both. Recorded
because Task 8's fix round predicted this case would diverge and it doesn't; see
`task-8-report.md` for why. Not listed as a divergence below since there isn't one.

## Divergences

1. **Sequence:** `"e\u{0300}\u{0301}\u{0302}"` (`e` + combining grave + acute + circumflex,
   3 marks). **Coordinate:** row 0, col 0. **Ours:** `"e\u{0300}\u{0301}"` (2 marks). **Rio:**
   `"e\u{0300}\u{0301}\u{0302}"` (3 marks). **Verdict:** design difference — mt-core caps
   combining marks per cell at `MAX_MARKS = 2` (`crates/mt-core/src/screen.rs`, "a base plus
   an accent, or Vietnamese base plus tone plus diacritic. Anything past that is dropped
   rather than paid for on every cell of every grid"); rio's `Extras::zerowidth` is an
   unbounded `Vec<char>`. The third mark survives only on rio's side. Not a bug in either
   engine — a documented capacity limit on ours.

2. **Sequence:** `"👨\u{200D}👩\u{200D}👧\u{200D}👦"` (family: man, woman, girl, boy — 4
   emoji joined by ZWJ). **Coordinate:** row 0, col 0. **Ours:** `"👨\u{200D}"` (first emoji
   plus the one ZWJ mark glued to it; the remaining three emoji land at cols 2, 4, 6, each
   with its own following ZWJ attached as a mark, per `mt-core`'s per-codepoint model — see
   `task-8-report.md` for the full per-cell dump). **Rio:** `"👨\u{200D}👩\u{200D}👧\u{200D}👦"`
   (the entire 7-codepoint sequence folded into one cell's `Extras::zerowidth`). **Verdict:**
   design difference — rio defaults `Mode::GRAPHEME_CLUSTER` on
   (`rio-vt` 0.5.24, `src/crosswords/mod.rs:521`) and segments the whole ZWJ sequence into one
   extended grapheme cluster; mt-core has no grapheme-cluster segmentation, only per-codepoint
   `unicode-width` (`crates/mt-core/src/width.rs`) plus the same mark-attachment logic that
   handles combining accents. Ruling (fix round 1): do not disable rio's clustering to make
   this agree — characterise the difference, since the migration has to account for it either
   way. **Note:** the original review proved this divergence at row 0 col 2, comparing base
   characters only (`.ch`/`c()`); with the full-text comparison this report's fix round added,
   the same input now diverges one cell earlier, at col 0 — under base-char-only comparison
   col 0 happened to agree (both sides' base char is the same first emoji). Not a regression:
   the more complete comparison finds an earlier, more accurate first mismatch.
