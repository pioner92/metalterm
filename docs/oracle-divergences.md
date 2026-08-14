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
   design difference, genuinely contested — but **not symmetric on spec-conformance grounds**,
   corrected here after fix round 1 flagged the first version of this entry as implying the
   wrong direction. After printing the 20th width-1 character on a 20-column line, both
   engines defer the wrap: the cursor stays parked on column 19 (`wrap_pending` / `should_wrap`)
   rather than advancing, until the next printable character actually arrives. `CSI K` (EL,
   "erase cursor to end of line") arrives first instead. mt-core's `'K'` handler
   (`crates/mt-core/src/term.rs`) is generic — it erases unconditionally from `t.col` (still
   19, per `print_char`'s deferred-wrap clamp) to `cols()` — so column 19 is erased. rio's
   `clear_line` (`rio-vt` 0.5.24, `src/crosswords/mod.rs:4377`) special-cases exactly this:
   `LineClearMode::Right if self.grid.cursor.should_wrap => return` — a deliberate no-op
   guard, not an oversight.
   **Which side is spec-conformant, read from the primary source, not inferred:** GitHub user
   j4james, on [alacritty#6159](https://github.com/alacritty/alacritty/issues/6159): "if you
   care about the DEC standards, erasing the `+` is technically the correct behavior. Per DEC
   STD 070, when a character is output on the last column of the page, it doesn't increment
   the column number — it just sets the 'last column flag' (this is documented on page
   5-141). Thus if you execute an EL at that point, it would have to erase that character."
   Alacritty maintainer chrisduerr, same thread: "Yes, this has been my understanding too.
   Which is likely why XTerm does this," and later, discussing whether to change it: "The
   current implementation right now seems technically correct and is likely the simpler
   implementation." **Erasing — mt-core's behavior — is the behavior DEC STD 070 specifies,
   and matches xterm, urxvt, and alacritty's original implementation.** mt-core arrives at
   this answer by accident of a generic `'K'` handler with no comment discussing the case at
   all, not by deliberately following the standard.
   rio's no-op is the deliberate departure, not the spec-conformant baseline. Despite agreeing
   erasing was "technically correct," chrisduerr still shipped
   [alacritty#6624](https://github.com/alacritty/alacritty/pull/6624) to stop doing it: real
   shells lean on `\e[K` to paint a whole line's background — the issue's OP notes this is the
   only way to background-fill a line "without knowing the size of the terminal" — and strict
   DEC-conformant erasure eats the last visible character out from under that idiom. rio's
   guard reads as inherited from this same considered position (rio's `Crosswords`/`Grid`
   architecture is closely related to alacritty's, post-#6624). It is not alone: chrisduerr,
   same thread, on kitty: "Kitty has the most sensible behavior I think. `\e[0K]` is ignored
   after the last column" — a third independent implementation making the identical deliberate
   choice. konsole has preserved the character since before this thread existed.
   **So:** mt-core's answer is the historically spec-conformant one (DEC STD 070, xterm,
   urxvt, alacritty-before-#6624); rio's is a considered, usability-motivated departure from
   that spec, shared with kitty and konsole. Neither reading is a defect and "non-blocking"
   still stands — if anything this strengthens "genuinely contested" rather than weakening it
   — but a reader should not take rio's deliberateness here as evidence it is the more
   *correct* side on spec grounds: on that specific axis, mt-core is. Practical consequence
   for the adapter: a full-width line redrawn with `\e[K` at end-of-line leaves one cell
   different between engines.

## Fuzz corpus sweep (Task 9)

`crates/mt-core/tests/oracle.rs`'s `random_streams_agree`, generator `random_stream` (ASCII
letters, Cyrillic `"абвгд"`, SGR 0–37, absolute cursor addressing, EL, CRLF — deliberately no
combining marks or grapheme clusters, since those are divergences 1–2 above and re-finding
them thousands of times would tell us nothing new). 400 ops per seed into a 20×8 grid.

- **Default sweep** (`MT_ORACLE_SEEDS` unset, 64 seeds, `0..64`): **5 of 64 seeds diverged
  (7.8%)**, one mismatching cell each — seeds 16, 22, 26, 50, 53. All five are divergence 3
  above (last column, ours blank, rio keeps the character): `seed 16: row 1 col 19`, `seed 22:
  row 2 col 19`, `seed 26: row 5 col 19`, `seed 50: row 3 col 19`, `seed 53: row 6 col 19`.
- **Widened sweep** (`MT_ORACLE_SEEDS=2000`, seeds `0..2000`), **rescanned exhaustively after
  fix round 1**: **171 of 2000 seeds diverged (8.55%)**, but that undercounts the actual
  finding, because `grids_match` — what the sweep originally used — returns on the *first*
  mismatching cell in row-major order per seed. A second, unrelated divergence hiding behind
  an already-known one in the same grid would have been invisible to the original filter. A
  full per-cell scan (`all_mismatches`, added in this fix round, walks every cell instead of
  stopping at the first) over the same 2000 seeds finds **177 mismatching cells**, not 171 —
  **five seeds carry more than one**: seed 480 (2), seed 505 (2), seed 1015 (2), seed 1219
  (3), seed 1272 (2). Checked structurally now, not by string-matching a formatted error:
  every one of the 177 cells matches divergence 3's exact signature (last column, ours a
  blank space, rio not) — **zero outliers**, confirmed by an exhaustive scan this time, so
  this sweep still found exactly one root cause, not several — the headline conclusion is
  unchanged, but the earlier "171" undercounted what was actually there by 6 cells across 5
  seeds, and the earlier "confirmed... zero outliers... programmatically" claim was not
  actually exhaustive when it was written (see fix round 1, `task-91011-report.md`).
- `random_streams_agree` does not assert the sweep empty (that would mean silently narrowing
  what it looks for, which the harness rules out). It now scans every cell per seed
  (`all_mismatches`) and asserts every mismatching cell found matches the one characterised
  signature above via a structural check (`is_known_pending_wrap_el_divergence`, checking
  parsed row/col/value rather than a substring of a formatted string); anything that doesn't
  fails loudly with seed and coordinate. `grids_match` — rebuilt on the same full scan,
  taking only the first result — is unmodified in its external behavior for every other
  caller; only the sweep's own bookkeeping accounts for a known, already-recorded divergence
  instead of re-reporting it as new every run.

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

**Seeds:** 2000 swept (`MT_ORACLE_SEEDS=2000`), **171 of 2000 seeds diverged (8.55%), 177
mismatching cells total** (five seeds carry more than one — four with 2, one with 3; see
"Fuzz corpus sweep" above) — all one root cause (divergence 3). Confirmed exhaustively, not
by sampling: every cell of every seed's grid was scanned (`all_mismatches`, fix round 1 —
the original 171-seed count came from a per-seed check that stopped at the first mismatching
cell and could not see a second one hiding behind it), and every one of the 177 mismatching
cells matches divergence 3's signature by a structural check on its parsed row, column and
value, not a substring match on formatted text. Zero cells outside that signature.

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
   by the fuzz sweep, not hand-written. Genuinely contested among real terminals — but not
   symmetric on spec grounds: DEC STD 070 p. 5-141 specifies erasing, and xterm, urxvt and
   alacritty's *original* implementation follow it, matching ours; rio's no-op is a
   deliberate, usability-motivated departure from that standard, shared with kitty and
   konsole and with alacritty's own implementation *after* alacritty#6624 deliberately
   reversed it. Mt-core is the spec-conformant side here, by accident rather than citation;
   rio is the considered departure. Non-blocking regardless: each occurrence is one or a
   few mismatching cells confined to one specific timing window (line filled to the exact
   width, then `EL` before any other character arrives), not a broad content or addressing
   defect, and an exhaustive scan of the 2000-seed sweep found no second root cause
   alongside it (177 mismatching cells, all one signature).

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

---

## A8 — второй эталон: `wezterm-term` (2026-08-14)

**Где теперь живёт оракул.** Всё, что выше, ссылается на `crates/mt-core/tests/oracle.rs`.
Файл переехал в `crates/mt-oracle/tests/oracle.rs` — крейт исключён из воркспейса, чтобы
эталоны не попадали в граф зависимостей продукта. Содержание сравнений не менялось.

**Что добавлено.** `wezterm-term`, пин на ревизию
`fe3006aefcdc4c22924e7bce966b2c430dade4f1`, как второй эталон. Он нужен не «для надёжности
вообще», а под конкретное правило: **расхождение с обоими эталонами при их согласии между
собой — наш баг; расхождение с одним — вопрос.** С одним rio правило не формулируется:
его `crosswords` несёт архитектуру и словарь alacritty, и согласие движка с собственным
родственником не свидетельствует ни о чём. wezterm — независимая линия.

**Измерено** (`the_consensus_rule_finds_no_bug_of_ours`, `MT_ORACLE_SEEDS=2000`, тот же
генератор и та же сетка 20×8, что у двустороннего прогона):

| величина | значение |
| --- | --- |
| строк с известной сигнатурой (расхождение 3) | **177** |
| расхождений с одним эталоном (rio ≠ wezterm) | **0** |
| наших багов по правилу консенсуса | **0** |

Число 177 совпадает с исчерпывающим двусторонним прогоном по тем же 2000 сидам — то есть
третий движок не нашёл ни одной новой оси расхождения, и ни одной строки, где мы неправы
против двоих.

**Что это меняет в вердикте по расхождению 3.** Раньше запись читалась как «rio
намеренно отступает от DEC STD 070, а kitty и konsole делают так же» — по трём чужим
реализациям, о которых известно из переписки в alacritty#6159, а не из собственного замера.
Теперь это **измерено на второй независимой линии**: wezterm ведёт себя как rio, из
неродственной кодовой базы. То есть на этой оси мы одни против двух прямо проверенных
движков плюс трёх известных по источникам.

Вердикт по существу не меняется — mt-core остаётся спец-конформной стороной по DEC STD 070,
и это по-прежнему выбор совместимости, а не дефект. Но взвешивать его теперь следует иначе:
это не «один движок чудит», а «весь современный мейнстрим читает иначе». Решение остаётся
за продуктом (пункт B3 плана укрепления), и аргумент «так делает только rio» больше
недоступен.

**Пределы этого замера, чтобы его не переоценили.** Ноль односторонних расхождений означает,
что на **этом** корпусе два эталона не расходятся между собой ни разу. Это не доказательство
их независимости — это граница корпуса: генератор даёт ASCII, кириллицу, SGR 0–37,
абсолютную адресацию курсора, EL и CRLF, и ничего из того, где эти движки могли бы
разойтись. Пока корпус не расширен (поток A1–A6 и E2), правило консенсуса подтверждено к
работе, но ещё ни разу не проверено в той ситуации, ради которой оно написано — когда
эталоны расходятся.

**Отменено.** Рекомендация в конце предыдущего раздела — «proceed to build the
`TerminalModel` adapter on `rio-vt`» — **более не действует**. Решение от 2026-08-14:
`mt-core` остаётся, внешние движки входят только как оракулы. Основание — в
`docs/superpowers/plans/2026-08-14-terminal-core-hardening.md`, раздел 1. Измерения выше
остаются в силе; вывод из них — нет.

---

## A1 — атрибуты ячейки (2026-08-14)

До этого прогона согласие по атрибутам не было установлено **ничем**. Тест выше называется
`plain_text_and_sgr_agree`, но все его сравнения идут через `ours`/`theirs`, а те читают
*текст*. Он доказывал, что символы переживают SGR-последовательность, а не что приехали
именно те атрибуты, которые она задала.

**Что сравнивается.** Шесть осей, которые все три движка хранят как флаги: bold, dim,
italic, underline, strike, hidden. Они не зависят от палитры и значат во всех трёх одно и
то же.

**Чего в сравнении нет и почему.** Цвет и SGR 7 (инверсия) исключены намеренно. `mt-core`
разрешает и то и другое **на записи**: ячейка хранит уже найденные по теме `fg: u32`/`bg:
u32`, а инверсия применяется перестановкой этих двух полей при записи (`term.rs`, «Set by
SGR 7; swaps fg and bg at write time»). rio и wezterm хранят инструкцию — логический
`AnsiColor`/`ColorAttribute` плюс бит INVERSE — и разрешают её на отрисовке, каждый по
своей палитре. Сравнение цветов между тремя измеряло бы, чья палитра чья, а не чей движок
прав; сравнение инверсии давало бы `false` у нас против `true` у обоих на каждой ячейке с
SGR 7 при том, что выглядят все три одинаково. Это **различие в устройстве**, а не дефект,
но у него есть следствие: у ячейки `mt-core` нельзя спросить, что программа задала — только
как ячейка выглядит.

Ещё две оси опущены, потому что их не может представить свидетель: у rio в `StyleFlags` нет
ни overline (SGR 53), ни blink (SGR 5), тогда как `mt-core` несёт оба, а wezterm отдаёт
`overline()`/`blink()`. Их включение произвело бы вечное одностороннее расхождение, которое
после первого раза не сообщает ничего.

### Находка 1 — наш баг, **исправлен**

`\e[1m` затем `\e[2m` оставлял ячейку одновременно жирной и бледной.

```rust
1 => self.pen.attrs |= flags::BOLD,     // было
2 => self.pen.attrs |= flags::DIM,
22 => self.pen.attrs &= !(flags::BOLD | flags::DIM),
```

Интенсивность по ECMA-48 — одна ось из трёх состояний: 1 повышенная, 2 пониженная, 22
обычная. Обработчик `22` гасил оба бита сразу, то есть модель была понята верно, но
сеттеры её не выражали. rio и wezterm держат интенсивность **перечислением**
(`Intensity::{Normal,Bold,Half}` у wezterm, `StyleFlags::DIM_BOLD` как отдельная
комбинированная величина у rio), поэтому второй SGR у них заменяет первый.

137 ячеек на 64 сидах. Исправлено: `1` теперь гасит DIM, `2` гасит BOLD. Прибито тестом
`bold_and_faint_replace_each_other_rather_than_stacking` в `term.rs`. После правки — **0 на
2000 сидах**.

Это **первый настоящий баг `mt-core`, найденный оракулом**, и найден он расширением вектора,
а не чтением кода: сам по себе `22`, гасящий оба бита, читается как правильный.

### Находка 2 — записана, не исправлена

Въезжающая прокруткой пустая строка не несёт атрибутов пера. Оба эталона несут.

Замерено `probe_failing_seed_row` (дамп всей сетки сида 0): на каждой ячейке **с символом**
все три движка совпадают бит в бит. Расхождение целиком в пустых ячейках. Фон мы переносим —
`t.pen.resolved(&t.theme).1` уходит в `scroll_up`/`erase_cells` — а флаги нет.

Видно глазом на подчёркивании и зачёркивании: строка, въехавшая под подчёркивающим пером,
у обоих эталонов подчёркнута по всей ширине, у нас чистая. 15196 ячеек на 2000 сидах.
Узко и малозаметно, но реально. В поток B — см. план укрепления.

### Находка 3 — про сами эталоны

На этой оси rio и wezterm расходятся **между собой** массово: 177699 ячеек на 2000 сидах.
wezterm держит перо и на никогда не писанных ячейках, rio — нет.

Это важно для чтения предыдущего раздела. На текстовой оси односторонних было ноль, и я
записал, что правило консенсуса ни разу не отработало в той ситуации, ради которой написано.
Теперь отработало: свидетели действительно независимы, расходятся друг с другом сплошь и
рядом, и правило именно поэтому смогло отделить наш баг (находка 1, против обоих) от
различия в устройстве (находка 3, между ними).

---

## A2 — позиция курсора (2026-08-14)

Ось, на которой стоит `readline`: он шлёт `CSI 6n`, чтобы выяснить, куда лёг перенесённый
приглашающий текст, и неверный ответ ломает редактирование строки при полностью корректной
на вид сетке. `replies_to_queries_agree` уже сравнивал **ответ** CPR на одном ручном
случае; здесь прогоняется сама позиция по всему корпусу и против обоих эталонов.

**Результат: 0 наших багов и 0 односторонних расхождений на 2000 сидах.**

Ноль односторонних здесь читается иначе, чем на текстовой оси. Там он означал узость
корпуса. Здесь — что три независимые реализации, включая нашу, ведут курсор через 400
операций адресации, переносов и прокрутки к одной и той же клетке. Корпус курсор
задействует плотно: абсолютная адресация в генераторе есть.

Отдельно проверено, что читатели действительно следят за курсором, а не возвращают
константу (`the_cursor_readers_actually_follow_the_cursor`): `\e[H`, `\e[3;5H`, пять
символов подряд, перевод строки — четыре случая, где правильный ответ виден глазом, и все
три движка дают его.

**Чего здесь нет.** Форма и видимость курсора не сравниваются. Позиция — единственная ось,
которую все три отдают в одинаковом виде без домыслов: `Term::cursor() -> (u16, u16)`,
`Crosswords::grid.cursor.pos`, `TerminalState::cursor_pos()`. Форма у нас живёт в настройках
рендерера, а не в модели, так что сравнивать её с моделями эталонов было бы сравнением
разных вещей.
