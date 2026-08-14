# Oracle divergences

Findings from `crates/mt-core/tests/oracle.rs`, the differential oracle comparing
`mt_core::Term` against `rio-vt`'s `Crosswords` on identical bytes. One line per divergence:
byte sequence, coordinate, what each side produced, verdict. Task 9 (fuzz corpus), Task 10
(replies to queries) and Task 11 (recorded frames, resize, final verdict) append to this
file; they do not replace it.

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

3. **Sequence:** `"абвгдабвгдабвгдабвгд\x1b[K"` (four copies of the 5-char, width-1 Cyrillic
   run "абвгд" — exactly fills a 20-column line — followed by `CSI K`, EL with the default
   parameter). Minimized by op-level ddmin from fuzz seed 16's 1086-byte, 259-op failing
   prefix (`crates/mt-core/tests/oracle.rs`,
   `erase_to_right_at_the_deferred_wrap_column_is_a_known_divergence`). **Coordinate:** row 0,
   col 19 (the last column). **Ours:** `" "` (erased). **Rio:** `"д"` (preserved). **Verdict:**
   design difference, and a contested one rather than a clean call. After printing the 20th
   width-1 character on a 20-column line, both engines defer the wrap: the cursor stays
   parked on column 19 (`wrap_pending` / `should_wrap`) rather than advancing, until the next
   printable character actually arrives. `CSI K` (EL, "erase cursor to end of line") arrives
   first instead. mt-core's `'K'` handler (`crates/mt-core/src/term.rs`) is generic — it
   erases unconditionally from `t.col` (still 19, per `print_char`'s deferred-wrap clamp) to
   `cols()` — so column 19 is erased. rio's `clear_line` (`rio-vt` 0.5.24,
   `src/crosswords/mod.rs:4377`) special-cases exactly this: `LineClearMode::Right if
   self.grid.cursor.should_wrap => return` — a deliberate no-op guard, not an oversight.
   Real terminals disagree with each other here: Ghostty's CSI reference documents EL-right
   as equivalent to ECH for the remaining columns "including the cursor" (i.e. erase), and
   that matches xterm, urxvt, and alacritty's *original* behavior
   ([alacritty#6159](https://github.com/alacritty/alacritty/issues/6159), which reports the
   erase as a bug) — matching mt-core. But alacritty's own maintainers then deliberately
   reversed that in
   [alacritty#6624](https://github.com/alacritty/alacritty/pull/6624) to no-op under a
   pending wrap instead, moving to agree with konsole and with what rio does today. So
   "preserve" is not a defect either — it is the considered position of at least one
   reference implementation's current maintainers, and rio's guard reads as inherited from
   that lineage (rio's `Crosswords`/`Grid` architecture is closely related to alacritty's).
   The asymmetry worth naming: rio's behavior is examined and deliberate (a guard with a
   clear condition); mt-core's is unexamined — the `'K'` handler has no comment weighing this
   case at all, unlike almost everything else in that file — but the behavior it happens to
   produce matches the terminal type mt-core advertises (`TERM=xterm-256color`). Practical
   consequence for the adapter: a full-width line redrawn with `\e[K` at end-of-line leaves
   one cell different between engines.

## Fuzz corpus sweep (Task 9)

`crates/mt-core/tests/oracle.rs`'s `random_streams_agree`, generator `random_stream` (ASCII
letters, Cyrillic `"абвгд"`, SGR 0–37, absolute cursor addressing, EL, CRLF — deliberately no
combining marks or grapheme clusters, since those are divergences 1–2 above and re-finding
them thousands of times would tell us nothing new). 400 ops per seed into a 20×8 grid.

- **Default sweep** (`MT_ORACLE_SEEDS` unset, 64 seeds, `0..64`): **5 of 64 diverged (7.8%)**
  — seeds 16, 22, 26, 50, 53. All five are divergence 3 above (last column, ours blank, rio
  keeps the character): `seed 16: row 1 col 19`, `seed 22: row 2 col 19`, `seed 26: row 5 col
  19`, `seed 50: row 3 col 19`, `seed 53: row 6 col 19`.
- **Widened sweep** (`MT_ORACLE_SEEDS=2000`, seeds `0..2000`): **171 of 2000 diverged
  (8.55%)**. Checked programmatically, not by eye: every one of the 171 matches divergence
  3's exact signature (`col 19`, ours `" "`) — zero outliers, so this sweep found exactly one
  root cause, not several.
- `random_streams_agree` does not assert the sweep empty (that would mean silently narrowing
  what it looks for, which the harness rules out). It asserts every divergence found matches
  the one characterised signature above; anything that doesn't fails loudly with seed and
  coordinate. `grids_match` itself is unmodified — only this test's bookkeeping accounts for
  a known, already-recorded divergence instead of re-reporting it as new every run.

## Replies to queries (Task 10)

`crates/mt-core/tests/oracle.rs`'s `replies_to_queries_agree` compares `TermState::reply`
against a `Collector` that gathers rio's `RioEvent::PtyWrite` events — a matching grid says
nothing about what went back to the child, which is what this test covers instead. Every
line below was measured (`replies_match`, printed with `--nocapture`), not predicted from
reading the source alone, though the source was read first (`term.rs`'s `csi_dispatch` `'c'`
/`'n'`/`'p'` arms; rio's `identify_terminal`, `device_status`, `report_private_mode` in
`crosswords/mod.rs`).

| Query | Bytes | Ours | Rio | Verdict |
| --- | --- | --- | --- | --- |
| DA1 (primary device attributes) | `CSI c` | `\x1b[?62;22c` (VT220, ANSI colour; no sixel, no OSC 52 — "claiming a capability we have not implemented is worse than staying quiet") | `\x1b[?62;4;6;22;52c` (VT220 + sixel(4) + selective erase(6) + ANSI colour(22) + OSC-52 clipboard(52)) | **Explainable, not blocking.** Both engines honestly advertise what they actually implement; rio implements sixel today and mt-core doesn't, so the two lists differ by construction. Pinned via `expect_err` in the test rather than asserted away. |
| DSR status ("are you OK") | `CSI 5n` | `\x1b[0n` | `\x1b[0n` | **Agrees.** Both sides hard-code the same fixed reply. |
| DSR cursor position (CPR) | `hello` + `CSI 6n` | `\x1b[1;6R` | `\x1b[1;6R` | **Agrees — and this is the one that matters.** `readline` sends this to work out where a wrapped prompt landed; a wrong answer breaks line editing while the grid still looks correct (`TermState::reply`'s own doc comment). Both sides format `row+1;col+1` off the live cursor after printing "hello", and land on the same position. This agreement is a corollary of Task 9's grid sweep holding for cursor addressing generally, not an independent guarantee — a future structural divergence in cursor tracking would show up here too. |
| DECRQM autowrap ("is DECAWM set") | `CSI ?7$p` | `\x1b[?7;1$y` (mode 7 = `t.autowrap`, default `true` → status `1`) | `\x1b[?7;1$y` (mode 7 = `NamedPrivateMode::LineWrap`, default `Mode::LINE_WRAP` set → `ModeState::Set as u8 == 1`) | **Agrees.** Same default, same reply format, on both sides. |

No blocking divergence found in this pass. The one query that would have blocked the
migration outright — DSR cursor position — agrees.

**Note for the adapter author:** DA1's divergence has a consequence beyond the reply bytes
themselves. If the adapter runs rio's model, the child is told sixel (`4`) and OSC-52
clipboard (`52`) exist, where today mt-core stays silent about both. A program that probes
DA1 and then emits sixel data on the strength of that answer will send bytes into whatever
metalterm's own renderer does with them — which is a separate question from whether rio's
*model* parses sixel, and worth checking explicitly rather than assumed from this test.

## Recorded fixture and reflow (Task 11)

**Recorded frame.** `recorded_frames_agree` replays `crates/mt-shell/tests/fixtures/
claude-welcome.bytes` — a real captured Claude Code welcome screen, 6263 bytes, already
exercised by `mt-gpu`'s own golden test. This task's brief named the fixture path as
`crates/mt-gpu/tests/claude-welcome.bytes` and its dimensions as 100×30; both are wrong.
Determined instead of assumed:

- **Path:** searching the whole worktree for `claude-welcome.bytes` (case-insensitive)
  returns exactly one file, `crates/mt-shell/tests/fixtures/claude-welcome.bytes`. Nothing
  exists under `mt-gpu/tests`.
- **Dimensions, 120×40, confirmed three independent ways:** (1)
  `crates/mt-gpu/tests/golden.rs`'s own test for this fixture declares `const COLS: u16 =
  120; const ROWS: u16 = 40;`; (2) commit `fa7948e`'s message states "replayed 6263 bytes
  at 120x40"; (3) `wc -c` on the fixture file itself reports exactly 6263 bytes, matching
  (2) exactly. All three agree.

Fed at the correct path and size (`grids_match(bytes, 120, 40)` via `include_bytes!
("../../mt-shell/tests/fixtures/claude-welcome.bytes")`, relative to
`crates/mt-core/tests/`): **agrees — all 4800 cells.** This is a real, hand-captured
terminal session (cursor addressing, SGR state, box-drawing redraw order from an actual
Claude Code run), not synthetic input, and it passes cell-for-cell.

**Reflow.** `reflow_after_resize_agrees` feeds 40 lines of 51-column content (2000
characters) into a 40×10 screen, then resizes both engines down to 20 columns
(`Term::resize` on ours, `Crosswords::resize::<Size>` on rio's) — a real rewrap of
already-wrapped scrollback, not just a narrower viewport on unwrapped lines. **Agrees — all
200 visible cells**, confirmed by dumping the reflowed grid directly rather than trusting
the pass alone: after the resize, both sides show lines `L037`/`L038`/`L039` (the last three
of the 40 written) each wrapped across three 20-column rows, with row 9 blank — real,
non-trivial rewrapped content, not two engines agreeing on an empty grid by coincidence.
**Scope note:** both engines reflow their *whole* scrollback on resize, but the test only
reads back the 10-row visible viewport after the resize — the rest of the reflowed history
above it (roughly 110 more rows, by rough count: 40 lines of 51 columns rewrapped at 20
columns is close to 3 rows per line, plus the trailing empty line, minus the 10 shown) was
reflowed by both sides but never compared cell-by-cell. Agreement here is evidence about
the viewport, not a claim that scrollback reflow was checked to the same depth.

## Verdict

**Seeds:** 2000 swept (`MT_ORACLE_SEEDS=2000`), **171 diverged (8.55%)** — all one root
cause (divergence 3), confirmed to have zero outliers by checking every divergence's
signature programmatically, not by sampling.

**Divergences (3 total, all "design difference," none "our defect" or "their defect"
outright):**

1. Combining marks past `MAX_MARKS = 2` (`"e\u{0300}\u{0301}\u{0302}"`, row 0 col 0): ours
   drops the 3rd mark, rio keeps it. A documented capacity limit on our side, not a bug.
2. ZWJ emoji grapheme clustering (`"👨\u{200D}👩\u{200D}👧\u{200D}👦"`, row 0 col 0): rio
   clusters the whole sequence into one cell (`Mode::GRAPHEME_CLUSTER` default on), ours
   spreads it per-codepoint. Rio is doing the Unicode-correct thing (UAX #29 extended
   grapheme clusters) here; ours is not — this is the one divergence that reads as a real
   capability rio brings, not a neutral difference.
3. `CSI K` (EL) issued while the cursor is in a deferred wrap at the last column
   (`"абвгд"×4 + "\x1b[K"`, row 0 col 19): ours erases the column, rio preserves it. Found
   by the fuzz sweep, not hand-written. Genuinely contested among real terminals (xterm,
   urxvt and alacritty *originally* erased, matching ours; konsole and alacritty *after*
   alacritty#6624 preserve, matching rio) — not a clean call either way. Non-blocking: it is
   a single-cell cosmetic difference confined to one specific timing window (line filled to
   the exact width, then `EL` before any other character arrives), not a broad content or
   addressing defect, and the 2000-seed sweep found no second root cause alongside it.

**Replies:** DA1 diverges and is explainable (both engines honestly advertise their real
capabilities — rio has sixel, ours doesn't). DSR status, DSR cursor position, and DECRQM
autowrap all agree. **DSR cursor position — the one query named in advance as blocking,
since `readline` depends on it to find where a wrapped prompt landed — agrees.**

**Reflow:** agreed, all 200 cells, confirmed non-trivially.

**Recorded real-world frame:** agreed, all 4800 cells.

**Recommendation: proceed to build the `TerminalModel` adapter on `rio-vt`.** Across a
2000-seed structural fuzz sweep, four hand-built edge cases, four reply queries, one real
captured session, and one real reflow, the oracle found exactly three divergences, all
design differences rather than defects on either side, two of which (marks cap, grapheme
clustering) are rio being *more* capable rather than less. The fuzz sweep's one new finding
(EL during a deferred wrap) is narrow, fully characterised, has real precedent as a
legitimately unsettled question among mainstream terminal emulators, and is not the kind of
divergence the brief named as disqualifying. The one query the brief named in advance as
capable of blocking the migration outright — DSR cursor position — came back clean. Nothing
found here argues for returning to the engine choice.
