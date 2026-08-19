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

   **Обновлено 2026-08-14 (B2): этот случай больше не расходится.** `MAX_MARKS` поднят
   2 → 3, потому что три знака нужны реальному тексту — библейскому ивриту с кантилляцией;
   замерено на Бытии 1:1, где три знака несут 2 базы из 18, а вьетнамский NFD, тайский,
   арабский и обычный иврит с огласовками укладываются в два. Расхождение не исчезло, а
   сдвинулось на один: тест `marks_past_our_cap_are_a_known_divergence` теперь на четырёх
   знаках, и рядом с ним `three_marks_now_agree_with_both_witnesses` — на трёх мы теперь
   совпадаем с **обоими** эталонами. Форма различия та же: фиксированный массив против
   неограниченного вектора. Подробности и цена — раздел B2 ниже.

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

---

## A3 — скроллбэк за вьюпортом (2026-08-14)

Всё, что сравнивалось до сих пор, останавливалось на вьюпорте: `our_cells`, `rio_cells`,
`wez_cells` и `wez_attr_grid` ходят по `0..rows`. Ушедшее за верхний край не сравнивалось
**ничем**, а это не второсортная часть буфера: по ней идёт поиск, из неё копируется
выделение выше окна, её же пользователь отматывает. И попадает туда строка **другим путём**
— её сперва пишут на экран, а потом переносят в историю, — так что расхождение в самом
переносе невидимо для всех измеренных ранее осей, сколь угодно зелёных.

**Результат на 2000 сидах: 0 наших багов, 0 односторонних.**

| величина | значение |
| --- | --- |
| строк истории сравнено | **37 398** |
| наших багов по правилу консенсуса | **0** |
| расхождений с одним эталоном (rio ≠ wezterm) | **0** |
| строк с известной сигнатурой (расхождение 3, `CSI K`) | 483 |
| полноширинных строк, совпавших у всех трёх | 6645 |
| расхождений по **глубине** истории (наших / односторонних) | **0 / 0** |

**Глубина — отдельная ось, и её нельзя увидеть построчным сравнением.** Три движка могут
совпасть на каждой общей строке и при этом разойтись в том, сколько строк дал один и тот же
поток. Замерено отдельно: на 2000 сидах все три получают одну и ту же глубину. Величина
живая, а не константа — по сидам она гуляет (22, 22, 30 на сидах 1–3, `probe_history_readings`),
то есть согласие достигается на переменной, зависящей от переноса, `EL` и адресации курсора
одновременно.

**Как выровнено.** Сравнение идёт **от низа**: самая свежая строка истории у всех трёх
лежит непосредственно над вьюпортом, и это единственный конец, который стыкуется без
допущения, что глубины равны. Выравнивание сверху превратило бы сдвиг на одну строку в
расхождение содержимого на каждой строке сразу — то есть сделало бы диагностику
бесполезной ровно там, где она нужнее всего.

**Известная сигнатура переехала в историю.** 483 строки — то же расхождение 3 (`CSI K` на
колонке отложенного переноса): строка, стёртая в последней колонке, не перестаёт быть ею,
уехав за верхний край. Доля сходится с видимой сеткой: 483 из 37 398 строк истории — 1.3%,
177 из 16 000 видимых строк — 1.1%.

### Два контроля, и почему одного мало

1. **Читатели действительно достают из-за вьюпорта**
   (`the_scrollback_readers_actually_reach_past_the_viewport`). Двенадцать нумерованных
   строк в восьмирядный экран: одиннадцать переводов строки, первые семь только опускают
   курсор до последнего ряда, значит уезжает ровно четыре. История обязана быть `L00..L03`,
   экран — `L04..L11`, у всех трёх. **Экран проверяется тоже**, не только история: именно он
   доказывает, что половины стыкуются без дыры и без нахлёста — читатель, ошибшийся на
   строку, всё равно дал бы двенадцать строк суммарно.

2. **Полноширинная строка не теряет последнюю колонку в истории**
   (`a_full_width_line_keeps_its_last_column_in_history`). Этот контроль появился не для
   полноты, а потому что без него исключение по известной сигнатуре ничего не стоит.
   `HistoryLine` **обрезает хвост из пробелов** на входе в историю («10 000 строк по 200
   колонок — 40 МБ почти одних пробелов»), а `write_chars` добивает обрезанное пробелами
   обратно. Значит обрезка, съевшая **настоящий** последний символ, дала бы **ровно ту же
   форму**, что расхождение 3: у нас пробел в последней колонке, у эталонов символ. Отличить
   их можно только одним: выживают ли полноширинные строки вообще. Проверено дважды —
   ручным случаем (заполнить 20 колонок, уронить строку в историю восемью переводами, `CSI K`
   не участвует) и счётчиком по всему корпусу: **6645 полноширинных строк совпали у всех
   трёх**, при 483 исключённых. Счётчик встроен в сам тест с проверкой `> 0`, чтобы
   исключение не могло однажды начать прикрывать общую потерю колонки.

Сверх этого перед вердиктом сделан дамп целиком (`probe_history_readings`, дисциплина из
раздела 4 плана): для сидов 0–3 печатаются глубина и низ истории всеми тремя читателями,
включая совпадающие строки. Строки там содержательные — смешанные кириллица с латиницей,
пробелы внутри строки, разная длина, — а не пустышки, на которых любое сравнение сойдётся.

### Пределы этого замера

- **Атрибуты в истории не сравниваются.** A1 меряет флаги только по вьюпорту; здесь ось —
  текст. Строка, уехавшая в историю с подчёркиванием, никем не проверена. Это же и есть
  место, где живёт находка 2 из A1 (въезжающая пустая строка не несёт пера).
- **Комбинирующие знаки в истории не сравниваются.** `LineRef` отдаёт историю по одному
  `char` на колонку (`write_chars`) — форма, в которой номер колонки означает то же, что у
  эталонов; `write_text` знаки несёт, но роняет колонки-продолжения и обрезает, так что его
  смещения текстовые, а не колоночные. Генератор свипа знаков не выдаёт **по построению**,
  так что на этом корпусе не теряется ничего; корпусу, который их выдаёт, понадобится
  поячеечный читатель на `LineRef`.
- **Потолок скроллбэка не достигнут ни разу.** У всех трёх он 10 000 строк, а корпус даёт
  ~19 строк истории на сид. Вытеснение самых старых строк — и, главное, согласие о том,
  *какая* строка вытесняется первой — не проверено вовсе.
- **Только основной экран.** Альтернативный экран (`?1049h`) корпус не трогает, а истории у
  него нет по определению — переключение и возврат не проверены.

---

## A4 — флаг переноса строки (2026-08-14)

Ось, на которой стоит перевёртка, и её не заменяет никакое согласие по **содержимому**: два
движка могут держать одни и те же символы и при этом расходиться в том, где начинается
логическая строка. Ошибись — и ресайз склеит не те строки, копия поставит перевод строки
посреди предложения или склеит то, что программа развела, а поиск фразы через перенос не
найдёт ничего. `mt-core` платит 80 КБ на полный десятитысячный скроллбэк за хранение этого
ответа (`HistoryLine::wrapped`), так что проверить его против кого-то стоит.

**Три движка держат его в трёх разных местах**, и это не деталь — из этого следует всё
остальное в этом разделе:

| движок | где живёт флаг | чем гасится |
| --- | --- | --- |
| `mt-core` | бит на **строке** (`Screen::wrapped`) | стиранием через последнюю колонку (`erase_cells_inner`) |
| `rio` | `WRAPLINE` на **последней ячейке** строки | перезаписью или стиранием этой ячейки |
| `wezterm` | атрибут `wrapped` последней ячейки (`Line::last_cell_was_wrapped`) | тем же |

### Находка 1 — наш баг, **исправлен**

**Перевод строки, выполненный на уже перенесённой строке, гасил её флаг.**

```rust
fn line_feed_wrapping(&mut self, wrapped: bool) {
    self.screen.set_wrapped(self.row, wrapped);   // было: явный LF писал сюда false
```

Замысел читался в комментарии: «автоперенос продолжает логическую строку, явный перевод
строки её заканчивает». Это верно для строки, которую программа только что писала, и неверно
для любой другой. Программа, которая адресует курсор назад на старую перенесённую строку и
выдаёт перевод строки, **не меняет в этой строке ничего**: она по-прежнему заполнена до края,
а следующая по-прежнему держит её продолжение. Флаг принадлежит содержимому, и гасить его —
работа `erase_cells_inner` («строка, чья последняя ячейка пуста, ничего не продолжает»), куда
уже сходятся EL, ED и обе прокрутки. Единственным местом, гасившим флаг **без изменения
содержимого**, был этот перевод строки.

Минимизировано с 343 операций до 19 (`probe_minimal_wrap_divergence`: сначала кратчайший
префикс сида, затем жадный ddmin по операциям — префиксы вложены, так что первый шаг это
просто скан). Ручные случаи из `probe_wrap_flag_readings` разделили причины окончательно: CUP
на перенесённую строку и `CR` — все трое держат флаг; CUP и `LF` — держат оба эталона, гасим
мы одни; `LF` со **следующей** строки — держат все трое. То есть дело именно в переводе
строки, выполненном на самой перенесённой строке.

**86 строк на 64 сидах. После правки — 0 на 2000 сидах.** Прибито двумя тестами в `term.rs`,
и оба проверены **инъекцией** — дефект возвращался в код, и оба краснели:
`a_line_feed_on_a_wrapped_row_does_not_unwrap_it` проверяет **две из трёх** сторон правила
(перевод строки флаг не трогает; стирание, покрывающее строку целиком, — гасит). Третьей
стороны на момент этой записи ещё не было: после `D-10`/`R4b-03` и `R3e-02` правило различает
и *частичное* стирание — `ECH` по одной колонке-продолжению флаг гасит, а печать в ту же
колонку его сохраняет. Этот случай данный тест не покрывает вовсе; его держит
`screen.rs`'s `erasing_only_the_continuation_column_drops_the_flag_and_a_print_keeps_it`. А
`a_line_feed_does_not_split_a_wrapped_line_at_the_next_rewrap` — то, ради чего флаг вообще
хранится: после сужения одна логическая строка из 21 символа перевёртывается как одна, а не
как 20 + 1.

**Основание правки — не «двое против одного».** Оба эталона держат флаг **на последней
ячейке**, поэтому события гашения у них нет и быть не может: это одно и то же
конструктивное решение, встреченное дважды, а не два независимых движка, согласившихся о
смысле. Правило консенсуса здесь весит меньше обычного, и опираться надо на внутреннюю
согласованность `mt-core`: флаг определён как свойство содержимого строки, все остальные
гашения принадлежат `erase_cells_inner`, и перевод строки был единственным исключением —
единственным местом, менявшим флаг у строки, содержимое которой не менялось.

**Что правка меняет в перевёртке, замерено** (`probe_rewrap_dump`, тот же минимизированный
случай, сужение до 12 колонок): до правки буфер 9 строк с хвостом `"абвг"` / `"д"` —
продолжение отломано на отдельную строку; после — 8 строк с хвостом `"абвгд"`. Это и есть
видимое пользователю следствие: та же строка, скопированная или найденная поиском, была
разорвана посередине.

Это **второй настоящий баг `mt-core`, найденный оракулом**, и снова расширением вектора, а не
чтением кода: сам по себе «явный LF заканчивает строку» читается как правильное правило.

### Находка 2 — записана, не исправлена

**Перезапись последней колонки перенесённой строки.** Мы флаг держим, оба эталона гасят.
117 строк на 2000 сидах, зафиксировано вручную в
`overwriting_the_last_column_of_a_wrapped_row_is_a_known_divergence`: 21 символ в 20 колонок
(строка 0 переносится, строка 1 держит 21-й), затем **один** символ поверх последней колонки
строки 0 — и больше ничего.

Это следствие таблицы выше, а не решения о том, что такое логическая строка. У них флаг ехал
на ячейке, ячейку переписали — флаг уехал с ней; у нас он на строке, а продолжение как лежало
на следующей строке, так и лежит, никем не стёртое. По **нашему собственному** определению
(«эта строка продолжается на следующей») `true` — согласованный ответ. Дефекта нет ни у кого.

**Из этого асимметрия, на которой стоит гейт.** Флаг, живущий на ячейке, может быть только
**потерян** относительно флага, живущего на строке, — приобрести он его не может ниоткуда.
Поэтому гейт A4 **направленный**:

- **оба эталона держат, мы потеряли** → нас ничто не оправдывает: две неродственные модели
  хранения обе сохранили факт, значит строка действительно продолжается, а мы это забыли.
  Это и есть гейт, и именно он поймал находку 1;
- **держим мы одни** → характеризованная сигнатура выше; считается и печатается, но не
  роняет прогон.

### Контроль

`the_wrap_readers_actually_see_a_wrap`: строка длиннее ширины обязана читаться `true`, её
продолжение — `false`, а две короткие строки, законченные программой, — `false` обе. Ловится
обе вырожденные ошибки сразу: читатель, застрявший на `false`, согласовался бы со всеми на
корпусе, где переносов мало, а застрявший на `true` — на корпусе длинных строк.

### Замер (2000 сидов)

| величина | значение |
| --- | --- |
| строк сравнено (история + экран) | **53 398** |
| из них перенесённых у нас | 8217 |
| наших багов по правилу консенсуса | **0** |
| известных (держим мы одни) | 117 |
| расхождений с одним эталоном | **0** |

### Пределы

- **Эталоны на этой оси не независимы.** Оба держат флаг на последней ячейке (см. таблицу),
  значит их согласие о том, что перевод строки флаг не гасит, — следствие общей конструкции,
  а не двух независимых прочтений семантики. Ноль односторонних расхождений здесь измеряет
  сходство их устройства, а не подтверждает нашу правоту; вес несёт внутренняя
  согласованность нашей собственной модели.
- **Перевёртку трёхсторонне гейтить на этом входе нельзя.** Замерено: после сужения до 12
  колонок наш буфер 8 строк, wezterm — те же 8, rio — 9 (лишняя пустая строка в хвосте).
  Эталоны расходятся между собой, то есть случай попадает в ветку «вопрос, не приговор».
  Поэтому следствие правки держит утверждение о **нашем** поведении
  (`a_line_feed_does_not_split_a_wrapped_line_at_the_next_rewrap`), а трёхсторонний
  `the_rewrap_of_the_wrap_flag_case_agrees` сообщает согласие только там, где эталоны
  согласны между собой.
- **Флаг переноса в альтернативном экране не проверен** — корпус его не трогает.
- **Корпус не выдаёт ни `ESC M`, ни `CSI L`**, то есть путей, где строка *переиспользуется*.
  После правки единственное гашение флага — стирание через последнюю колонку, и свип не
  заметил бы, если бы какой-то из этих путей перестал через него проходить. Закрыто отдельным
  тестом `a_recycled_row_does_not_inherit_a_wrap_flag` (прочитано и в коде: и `scroll_up`, и
  `scroll_down` гасят вставленные строки через `erase_cells_inner`).
- **Ноль односторонних на самой оси флага — снова граница корпуса,** а не доказательство:
  генератор не выдаёт ни `DECAWM off`, ни широких символов.

---

## A5 — состояние мод (2026-08-14)

**Чем меряется.** DECRQM: программа спрашивает `CSI ? N $ p`, терминал отвечает
`ESC [ ? N ; S $ y`. Это единственная единица, в которой говорят все трое, и это то, что
реально доходит до программы — комментарий в `term.rs` не зря называет tmux и neovim,
которые щупают `?2026` перед тем, как им пользоваться. Чтение полей вместо ответа
потребовало бы публичных геттеров на `mt-core`, написанных ради теста, и сравнивало бы три
частных словаря между собой.

**Три чтения на моду:** по умолчанию, после `h`, после `l`. Третье не для полноты — без него
«моду не отслеживают» неотличимо от «отчёт залип на константе».

**Исчерпывающе, а не выборкой, и корпус не тронут.** Моды перечислимы, поэтому спрашивается
каждая в каждом состоянии. Добавление мод-операций в `random_ops` сдвинуло бы все числа,
записанные для A8, A1, A3 и A4, — дорогая плата за худшее измерение.

| величина | значение |
| --- | --- |
| мод в таблице | 22 (20 приватных + IRM и LNM в ANSI-форме) |
| вопросов, где оба эталона живые | **39** |
| согласий | 36 |
| наших багов | **0** |
| различий в поддержке | 3 (все — `?1005`, мышь UTF-8, которой у нас нет) |
| односторонних | 0 |
| **мод, где свидетеля нет вовсе** | **9 из 22** |

### Главная находка: на девяти модах свидетельствовать некому

`?9`, `?12`, `?47`, `?66`, `?1007`, `?1047`, `?1049`, `?2026`, `?2027` — здесь один или оба
эталона отвечают **константой**: их ответ одинаков после `h` и после `l`. На пяти из них
(`?47`, `?66`, `?1047`, `?2026`, `?2027`) молчат оба.

Разобрано по исходникам, а не по совпадению чисел:

- **`?2026`, синхронный вывод.** Оба отвечают «сброшено» **зашитой константой**, и это
  видно в их исходниках дословно. У wezterm обе ветки set/reset пусты с пометкой «This is
  handled in wezterm's mux», а ветка запроса — `decqrm_response(mode, true, false)` с
  комментарием «if we get here, then it isn't enabled, so we always report false». У rio моду
  **обрабатывает парсер, а не модель**: `performer/handler.rs` перехватывает ровно
  `\e[?2026h`/`\e[?2026l`, чтобы копить кадр, а `Crosswords::report_private_mode` отвечает
  `NamedPrivateMode::SyncUpdate => ModeState::Reset` — литералом, без обращения к состоянию.
  Так что «согласие» здесь буквально записано в двух чужих файлах, а не измерено.
- **`?1049`, альтернативный буфер.** wezterm его реализует, и это **замерено, а не выведено
  из общих соображений** (`probe_wez_alt_screen`): после `?1049h` экран показывает
  `"alternat"`, после `?1049l` возвращается `"primary "` — переключение и восстановление
  работают. При этом на DECRQM он отвечает «не поддержано». Реализация и отчётность у него
  разъехались, и это единственное основание для предела «ось меряет сообщаемое, а не
  реализованное» ниже.

**Чем это едва не кончилось.** Первая версия гейта поймала ровно один «наш баг»: `?2026`
после `h` — у нас Set, у обоих Reset. По правилу консенсуса это приговор. На деле права
наша сторона: мы единственные, кто моду отслеживает, а «согласие» двух эталонов было
согласием двух констант. Это ловушка из раздела 4 плана, вывернутая наизнанку: там ничего не
видел *читатель*, здесь ничего не видит *свидетель*, а выглядит это одинаково — как
расхождение.

**Защита правила, записанная в самом тесте.** Эталон, чей ответ не меняется между `h` и `l`,
свидетелем на этой моде не считается, и правило консенсуса к ней не применяется — мода
уходит в счётчик «без живого свидетеля» с именами и с тем, кто из троих её всё-таки ведёт.
Зеркальный случай отдельной ветки не требует: если оба эталона моду ведут, а мы нет, наши
ответы разойдутся с их построчно, и обычный гейт скажет об этом с подробностями.

Это не ослабление сравнения ради зелени. Ослабление — это исключить расхождение; здесь
исключается **свидетельство, которого нет**, и цена записана явным числом: девять мод из
двадцати двух остаются непроверенными никем.

### `?1005` — единственное различие в поддержке, и это выбор, а не дефект

Три строки «различий в поддержке» — это одна мода в трёх состояниях: `?1005`, мышь UTF-8.
Мы отвечаем «не поддержано», оба эталона моду ведут.

**Что она делает.** Оригинальная кодировка отчёта мыши шлёт координату одним байтом `32 + n`,
поэтому упирается в 223. `?1005` — первая попытка xterm это обойти: та же схема, но байт
кодируется как UTF-8. `?1006` (SGR) — вторая попытка и та, которой пользуются все: она есть
у нас (`mouse.rs`, `Tracking::sgr`).

**Что у нас происходит за 223-й колонкой сейчас.** Ничего не отправляется — сознательно:
«программа переживёт пропавший отчёт куда лучше, чем неверный» (`mouse.rs`, `LEGACY_MAX`).
Там же прямо написано, что этот предел и есть причина существования 1006.

**Кто из эталонов её реализует.** Проверено по исходникам, а не по ответу DECRQM — тот
показывает только отслеживание бита:

- **wezterm — реализует полностью.** `?1005h` ставит `mouse_encoding = MouseEncoding::Utf8`,
  и `terminalstate/mouse.rs` действительно кодирует координаты (`encode_x10_or_utf8`).
- **rio-vt — ведёт бит и сообщает его**, но кодировщика мыши в этом крейте нет вовсе: он
  живёт во фронтенде rio. Из `rio-vt` нельзя заключить, что мода работает.

**Вердикт: не добавлять, пока не найдётся программа, которой это нужно.** Пострадать может
только та, что запросила `?1005`, но не `?1006`, и только в окне шире 223 колонок; всё
современное (tmux, vim, neovim, htop, fzf) просит SGR. Цена ошибки несимметрична: сегодня мы
честно отвечаем «не поддержано», и программа откатывается на то, что у нас есть, — а
заявленная, но чуть неверно закодированная поддержка сломала бы клики, которые сейчас просто
не приходят. Если решение изменится, работы немного: флаг в `Tracking`, ветка в `encode`,
арм в DECRQM и тесты.

### Ловушка: ответы wezterm асинхронны

Его writer — `BufWriter<ThreadedWriter>`: каждый ответ уходит **фоновому потоку** по каналу,
и этот поток никто не join-ит. Читать буфер сразу после `advance_bytes` — гонка, а не
измерение.

Замерено, а не предположено: первая версия читателя вернула `Silent` на все 66 вопросов, и
**гейт при этом прошёл** — каждая строка уходила в «эталоны расходятся между собой», то есть
в вопросы, а не в баги. Зелёный прогон, в котором треть свидетельств не видит ничего.

Лечится не сном. После настоящего запроса дописывается DA1, и буфер ждут, пока не придёт
ответ **на него**: канал FIFO и разгребает его один поток, значит приход маркера доказывает,
что всё, что собирался произвести настоящий запрос, уже пришло — **включая ничего**, честный
ответ для моды, о которой wezterm не отчитывается. DA1 годится маркером потому, что состояния
не меняет, а его ответ здесь единственный оканчивается на `c`.

Положительный контроль оси ловит ровно эту форму ложной зелени: `?25` спрашивается в обоих
состояниях, и каждый ответ обязан быть настоящим, а не `Silent`.

### Попутно исправлен неверный факт в нашей же обвязке

Комментарий у `wez_term` утверждал: «wezterm оставляет DECAWM встраивателю, а двое других
переносят по умолчанию», — обобщение из того, что тесты wezterm шлют `?7h` руками. Замерено
(`probe_wez_autowrap_default`): wezterm **переносит по умолчанию** — 25 символов в
20-колоночный экран заполняют строку 1 без всякого `?7h`, и DECRQM `?7` до любых байт
отвечает «установлено». Инъекция ничего не исправляет; она оставлена как страховка на случай,
если эталон однажды сменит умолчание, и комментарий приведён в соответствие с замером.

### Пределы

- **Ось меряет сообщаемое состояние, а не реализованное.** `?1049` у wezterm работает, но
  через DECRQM не сообщается. «Не поддержано» в этой таблице означает «не отчитывается», и
  выводить из него «не реализовано» нельзя.
- **Взаимодействие мод не проверяется.** Каждая спрашивается в одиночку, на свежем движке.
  Порядок, вложенность (`?1049` поверх `?47`), поведение после DECSTR и RIS — не тронуты.
- **Девять мод остаются без свидетеля.** Что с этим делать — вопрос не оракула, а выбора:
  либо сверять их со **спецификацией** (xterm ctlseqs, DEC), что на перечислимой оси и есть
  подходящий авторитет и стоит ноль зависимостей, либо подключать третий эталон
  конформансной школы (libghostty ведёт DECRQM аккуратно и как раз проталкивал `?2026`).
  Второе — отдельная задача потока A, а не довесок к A5.

---

## A6 — семантические зоны OSC 133 (2026-08-14)

**Обследование свидетелей сделано до гейта, а не после** — урок A5, применённый заранее.

| движок | форма | классы |
| --- | --- | --- |
| наш | на строку, выводится из блоков (`RowSemantic`) | PROMPT, INPUT, OUTPUT + состояние блока |
| rio | на строку (`Row::semantic_prompt`) | None, Prompt, PromptContinuation |
| wezterm | **на ячейку** (через перо) плюс зоны сверху | Output (умолчание), Input, Prompt |

Из этого следует объём задачи, и он меньше, чем название пункта обещает:

- **rio разбирает только `A` и `P`**, а `B`, `C` и `D` выбрасывает (`performer/osc.rs`,
  `_ => None`). Понятия ввода и вывода у него нет вовсе.
- **У wezterm `SemanticType` по умолчанию `Output`**. Значит ячейка после `133;C` читается
  ровно так же, как ячейка, которую не метили никогда: подтвердить согласие такое сравнение
  может, различить — нет. Та же пустая форма, что у глухих свидетелей A5.

**Поэтому:** строка промпта гейтится трёхсторонне, ввод меряется против одного wezterm и
записан как вопрос, вывод не сравнивается вовсе — и это находка, а не пропуск.

| величина | значение (2000 сидов) |
| --- | --- |
| строк промпта у нас | **4524** |
| наших багов по правилу консенсуса | **0** |
| продолжений перенесённого промпта (wezterm один) | 2165 |
| прочих односторонних | **0** |
| строк ввода: у нас / у wezterm / совпало | 5829 / 5284 / **5284** |
| строк ввода только у нас | 545 |
| строк ввода только у него | 0 |

### Одна разница форм, видимая с двух сторон

Обе характеризованы замером, обе — «на ячейку против на строку», а не дефект:

1. **Продолжение перенесённого промпта.** Промпт, не поместившийся в 20 колонок, пишет
   ячейки и на следующую строку. wezterm метит ячейки, поэтому зовёт промптом обе строки;
   мы и rio метим строку, на которой пришёл `A`, — одну. 2165 строк на 2000 сидах.
2. **Пустая команда.** `133;B`, за которым сразу `CRLF`: мы помечаем строку как ввод
   (`input_start` на ней), wezterm — нет, метить нечего, ячеек не написано. Проверено ручным
   случаем (`probe_empty_command_input_row`) и **посчитано структурно**: 545 строк на 2000
   сидах, необъяснённых 0.

   Счётчик стоило написать не только ради строгости. Первая его версия искала эту форму
   только на строке приглашения и оставила **199 из 545 необъяснёнными** — оказалось, что при
   перенесённом промпте `B` приходит на его *продолжение*, которое строкой приглашения мы не
   считаем. Ручная проверка одного случая эту половину не увидела бы вовсе; ровно так
   «характеризованное расхождение» и превращается в необнаруженное второе.

### Своя корпус-форма, и почему не общая

Генератор `prompt_stream` повторяет форму реальной сессии: `133;A` → приглашение → `133;B` →
набранное → `133;C` → вывод → `133;D;status`. Длины случайны, и **промпт умеет не помещаться
в строку** — без этого корпус не достигал бы случая, на котором формы обязаны разойтись, и
отрапортовал бы согласие, которого не проверял.

`random_ops` не тронут: он не выдаёт OSC 133 вовсе, а добавление сдвинуло бы все числа,
записанные для A8, A1, A3, A4 и A5.

**`?1049` в генераторе отсутствует намеренно.** `Term::row_semantic` на альтернативном экране
отдаёт умолчание, а оба эталона свои метки сохраняют, — корпус с переключением экрана
изготовил бы расхождение нашей же постройки вместо того, чтобы найти чужое.

### Что осталось без свидетеля — назвать поимённо, как в A5

OSC 133 — это четыре маркера и состояние блока. Из них проверено:

| маркер / величина | кем засвидетельствовано |
| --- | --- |
| `A` — начало приглашения | **всеми тремя**, гейт |
| `B` — начало ввода | одним wezterm, измерение без гейта |
| `C` — начало вывода | **никем**: у rio нет, у wezterm умолчание совпадает с меткой |
| `D` — код возврата | **никем**: rio выбрасывает, wezterm в модели не хранит |
| граница блока, RUNNING / FAILED / COMPLETE | **никем**: понятия блока нет ни у одного |
| `prompt_col` (колонка, с которой начался промпт) | **одним wezterm, и не сравнивалось**: `SemanticZone` несёт `start_x`/`end_x`, у rio метка на строку без колонки |
| семантика в истории | **не сравнивалась**: `row_semantic` отвечает только за вьюпорт |

То есть богатая часть нашей модели — блоки, коды возврата, колонка промпта — не проверена ничем
и проверена быть не может этими двумя эталонами. Это не повод её упрощать: она несёт
интерфейс (подсветку блоков, статус команды), которого у эталонов просто нет. Но и записывать
A6 как «ось закрыта» нельзя — закрыт один маркер из четырёх.

### Пределы

- **Только основной экран и только вьюпорт.** `Term::row_semantic` отдаёт умолчание и на
  альтернативном экране, и для строк за пределами видимых.
- **Ввод сравнён с одним свидетелем.** 545 расхождений из 5829 — все одной формы (пустая
  команда), и «все» здесь посчитано структурно, как и на оси промпта: необъяснённых 0, тест
  падает на любой строке, которая под сигнатуру не подошла. Но свидетель один, поэтому
  вердикта тут нет и быть не может — только вопрос.
- **Сигнатуры A6 опираются на флаг переноса из A4.** Если гейт A4 покраснеет, обе сигнатуры
  здесь недействительны: неверный флаг переноса тихо переведёт настоящие расхождения в
  разряд известных. Записано и в коде, у `wrapped_into_row`.
- **Терминатор OSC один.** Генератор шлёт `BEL`; форма с `ST` (`ESC \`) не проверялась ни на
  одном из трёх.

---

## A9 — спецификация как свидетель (2026-08-14)

Пункт вырос из A5 и A6, которые пришли к одному: **там, где наша модель богаче эталонов,
двух свидетелей не хватает.** Девять мод из двадцати двух и три маркера OSC 133 из четырёх не
проверял никто. Оракул тут бессилен по построению — движок, отвечающий константой, не
свидетель, — но на перечислимой оси авторитет и не должен быть движком.

**Источник:** ctlseqs xterm (invisible-island.net), раздел DECRQM. Оттуда, дословно:
ответ `CSI ? Ps ; Pm $ y`, где `Pm` — **0 не распознано, 1 установлено, 2 сброшено,
3 установлено постоянно, 4 сброшено постоянно**. Наш формат совпадает.

### Инвариант, который из этого следует

Статус `0` — это не «выключено», это «такой моды не знаю». Значит **мода, на которую
терминал реагирует, отвечать нулём не имеет права**: программа, спросившая до того, как
что-то менять, услышит, что моды не существует. Цена этого записана в самом `term.rs`, в
комментарии к арму `?2026`: «tmux и neovim щупают `?2026` перед использованием и читают `0`
как „не поддерживается“».

Проверка живёт в `crates/mt-core/src/term.rs`
(`decrqm_never_calls_a_mode_we_act_on_unrecognized`), **не в оракуле** — ей не нужен ни один
эталон. Это и есть, в миниатюре, критерий выхода из плана: ядро само себе эталон.

**Списка реализованных мод в тесте нет намеренно** — он бы разъехался с обработчиком
`'h'`/`'l'` при первом же добавлении. «Мы моду ведём» выводится: ответ после `h` отличается
от ответа после `l`. Свип идёт по всем номерам 1..2100.

### Находка: `?12` (мигание курсора)

Единственная мода, нарушающая инвариант. По умолчанию мы отвечаем **0**, а на `h` и `l`
реагируем — то есть до первого обращения программа слышит «моды не знаю», после — «знаю».
**Способность как будто появляется посреди сессии.**

Причина видна в коде: `cursor_blink` — это `Option<bool>`, и `None` значит «курсором ещё
владеет настройка пользователя, не приложение». Мысль верная, но у DECRQM нет статуса для
«никто не заявлял права», и внутреннее третье состояние утекает в протокол на место, которое
уже занято другим смыслом.

**Вердикт: решение о совместимости, а не дефект — и оно записано, а не принято молча.**
Однострочная правка известна и проверена (`12 => Some(t.cursor_blink.unwrap_or(false))`,
инъекция роняет тест ровно так, как должна), но она меняет наблюдаемое поведение по
отношению к приложениям: сегодняшний `0` их отпугивает и тем самым **сохраняет настройку
пользователя**, а честный `2` разрешает приложению взять мигание под контроль и вернуть его
в «выключено», даже если пользователь просил обратного. Выбор за продуктом; тест закрепляет
`?12` как единственное исключение поимённо, так что молча их станет два — не выйдет.

### `?2026` — вторая спека, и она закрывает вопрос из A5

xterm про 2026 не знает вовсе, его авторитет — спецификация синхронного вывода. Оттуда:
«если вы не получили ничего (DECRQM не реализован вовсе) или получили `CSI ? 2026 ; 0 $ y`,
синхронный вывод не поддерживается»; 0 и 4 читаются как «нет», 1 и 2 — как «да».

Значит наш ответ (`2` по умолчанию, `1` внутри кадра) **спец-конформен**, а вопрос из A5
закрыт с другой стороны: правило консенсуса едва не назначило нам баг там, где мы правы, и
теперь это подтверждено не тем, что эталоны молчат, а тем, что говорит спека.

Попутно: константа `Reset`, которую отвечают оба эталона, по этой же спеке означает
«поддерживается». Для `wezterm-term` и `rio-vt` по отдельности это заявка на то, чего в их
моделях нет; честной она становится только в составе целых продуктов, где моду реализует
внешний слой (у wezterm — mux).

### Что A9 закрыл, а что нет

**Закрыто.** Формат ответа DECRQM, смысл статусов, и главное — инвариант «мода, на которую
реагируем, не отвечает нулём» теперь гейт, а не мнение. Список реализованных мод в тесте не
записан, а выводится, так что от добавления моды он не разъедется.

Но «держится сам» — не про всё, и границу стоит назвать. Выведенная часть ловит
несогласованность отчёта (форму `?12`); закреплённый набор ловит пропажу целого арма. Ни та,
ни другая не поймает арм, отвечающий **неверно, но связно** — скажем, `0` на состояние,
которое мода на самом деле ведёт, если так отвечать и после `h`, и после `l`. Такой арм
выпадет из набора и будет неотличим от нереализованной моды. Для этого нужен либо свидетель,
либо ещё одно утверждение спеки — сегодня нет ни того, ни другого.

**Обе половины теста доказаны инъекцией, и вторая половина инъекцией же и найдена.** Первая
версия проверяла только выведенное «мы моду ведём» — и не поймала удаление целого арма
DECRQM: мода тогда отвечает нулём во всех трёх состояниях и выглядит как нереализованная,
`h` и `l` согласны, свип её пропускает. Поэтому рядом стоит закреплённый поимённо набор мод,
на которые мы отвечаем; удаление арма меняет набор и роняет тест. Ловушка найдена не
рассуждением, а тем, что инъекция не сработала.

**Не закрыто, и это надо назвать.**

- **Семантика самих мод по-прежнему без свидетеля.** Проверено, что мы честно сообщаем о
  поддержке, а не что `?47` переключает буфер так же, как xterm, и что умолчания верны.
  Инвариант — про честность отчёта, а не про поведение.
- **Умолчания xterm по этим модам в ctlseqs не описаны.** Документ даёт строку описания и
  ничего не говорит о состоянии при старте для 9, 12, 47, 66, 1005, 1007, 1047, 1049.
- **`?2027` (кластеры графем) — авторитета не искали.** У xterm его нет, как и 2026; мы моду
  не реализуем и честно отвечаем 0, так что вопрос сейчас пустой, но если её когда-нибудь
  добавят, спеку надо будет найти.
- **OSC 133 спекой ещё не закрыт, но закрывается тем же приёмом — проверено, а не
  предположено.** A6 оставил без свидетеля `C`, `D`, границы блоков и код возврата.
  Документация iTerm2 по escape-кодам их описывает: `OSC 133 ; D ; [Ps] ST`, где «`[Ps]` —
  код возврата команды, число от 0 до 255 одной или несколькими десятичными цифрами», а
  текст между `B` и `C` «за вычетом хвостовых пробелов считается введённой пользователем
  командой». То есть у трёх маркеров, которых не знает ни один эталон, письменный авторитет
  есть, и он даёт проверяемые утверждения — ровно как ctlseqs дали инвариант для DECRQM.
  Это следующая задача того же рода, а не пустая клетка.

---

## B2 — потерянные комбинирующие знаки (2026-08-14)

Первая дыра из потока B, закрытая по существу. Нашёл её оракул (расхождение 1), но
формулировка в плане описывала её **шире, чем она есть**, и первым делом это пришлось
поправить замером.

### Что план утверждал и что оказалось

Записано было: «видимая порча текста для вьетнамского, иврита с огласовками, тайского».
Посчитано по реальному тексту — сколько знаков идёт подряд на одну базу:

| текст | максимум знаков на базу |
| --- | --- |
| вьетнамский NFD («Tiếng Việt rất đẹp») | 2 |
| тайский | 2 |
| арабский (лам + шадда + фатха) | 2 |
| иврит с огласовками, без кантилляции | 2 |
| Псалом 23:1 | 2 |
| **Бытие 1:1 с кантилляцией** | **3** (у 2 баз из 18) |

То есть три из четырёх названных языков в старый предел укладывались. Теряет ровно один
случай — **библейский иврит с кантилляцией**, где база несёт согласный + дагеш + огласовку +
акцент. Четвёртый знак не понадобился ни одному проверенному тексту.

Отдельно: эмодзи с ZWJ (расхождение 2) этой правкой **не** чинятся и не могли — там другой
механизм, сегментация на графемные кластеры, а не число знаков.

### Правка: две константы, а не одна

`MAX_MARKS` 2 → 3 — и вместе с ним `mt_atlas::MAX_CLUSTER_PARTS` 3 → 4.

**Это главное в задаче.** Поднять только первую значило бы хранить знак, который никогда не
нарисуется: атлас строит ключ кластера в массиве `[(FontId, u16); MAX_CLUSTER_PARTS]` и лишнюю
часть молча отбрасывает. Ячейка тогда несёт текст, которого экран не показывает, — хуже, чем
честный предел. Найдено чтением тела `index_for_cluster`, а не его сигнатуры: сигнатура берёт
`&[char]` и выглядит безразличной к длине.

Общей константой это не выражается: `mt-atlas` растеризует глифы и о модели терминала не
знает, импортировать в него `mt-core` значило бы вывернуть слои. Поэтому парность проверяется
оттуда, где видно обе, — `mt-gpu`, тест `the_two_mark_caps_stay_paired`.

### Гейт — на уровне атласа, а не ячейки

Тест «в ячейке лежат три знака» доказывает хранение, а утверждение-то другое: третий знак
**рисуется**. Поэтому `a_third_combining_mark_reaches_the_atlas` требует, чтобы база с тремя
знаками дала индекс глифа, **отличный** от той же базы с двумя. Ровно этот тест и упал бы на
половинчатой правке.

### Цена, числом

- `Marks`: 8 → 12 байт на ячейку.
- Массив выделяется **лениво и целиком**: сессия без единого комбинирующего знака платит
  **ноль**, сессия с любым — за всю сетку. На 200×50 это 120 КБ вместо 80 КБ.
- Строки истории, несущие знаки, — в 1.5 раза больше; строки без знаков не платят ничего.
- `SourceCell` (временная структура кадра): 28 → 32 байта.

Закреплено тестом `the_mark_cap_costs_this_many_bytes`, чтобы следующая правка `MAX_MARKS`
проявилась числом, а не медленным сползанием.

### Цена по времени — замерена A/B, и это не то же самое, что строка в таблице пяти движков

Вопрос «не сделали ли хуже» на этой правке законный: `SourceCell` несёт `Marks` внутри себя и
строится на каждую видимую ячейку каждый кадр. Замерено `probe_viewport_read_cost`
(release, 200×50, лучшее из 40 внутри прогона, по нескольку прогонов на точку):

| `MAX_MARKS` | `SourceCell` | пол по прогонам | прогоны |
| --- | --- | --- | --- |
| 2 | 28 Б | **0.77 нс/ячейку** | 1.04, 0.89, 0.77, 0.77 |
| 3 | 32 Б | **0.86 нс/ячейку** | 1.30, 0.91, 0.86, 0.86, 0.86 |

**+0.09 нс на ячейку, около 12% на этом узком пути** — то есть +0.9 мкс на чтение вьюпорта
в 10 000 ячеек. Пол у каждой точки повторился несколько раз, так что различие устойчивое, а
не разброс.

Мимоходом — иллюстрация к правилу «лучшее из N, никогда не среднее» из раздела 4 плана:
самый первый прогон дал 0.86 против 1.04 и читался как «стало быстрее». 1.04 оказалось
разогревом, а не полом.

**Чего этим замером делать нельзя.** Он даёт 0.8–0.9 нс/ячейку, тогда как таблица пяти
движков записала для `mt-core` **2.2 нс**. Значит проба меряет более узкий путь (её цикл
потребляет только `ch` и `fg`, и оптимизатор часть построения структуры наверняка выкидывает).
Она годится как A/B-инструмент на одной машине и **не годится** для обновления той строки
таблицы.

**Что в таблице не поменялось вовсе.** «RAM 10k строк — 18.8 МБ», где `mt-core` первый из
пяти: этот замер сделан на тексте **без** комбинирующих знаков, а массив и `Box` под них
выделяются только когда знак появился. Парсинг, перевёртка, вклад в бинарь и число крейтов
правкой не затронуты ни на байт.

---

## B1 — `the_anchor_fills_with_history_but_not_after_a_clear` (2026-08-15)

**Вердикт: дефект теста, не продукта. И это не #63.** Якорь считался правильно во всех
измеренных случаях; неверна была константа в утверждении.

### Что утверждал тест на самом деле

```rust
assert!(gap > f64::from(rows as u16) - 4.0, "a fresh session lost §5's anchor: …");
```

`gap` — это `rows − used_rows`, где `used_rows = max(content_rows, cursor_row + 1)`. Значит
арифметически утверждение читается как **«живой экран занимает меньше четырёх строк»** — то
есть «приглашение оболочки разработчика короче четырёх строк». В прозе оно не говорит ничего:
про якорь там нет ни слова. А живой экран здесь — настоящий: `FeedProbe::new` поднимает
`Session::spawn` → `pty.rs` → **`$SHELL` пользователя**.

### Замер, две точки по N=20

Приглашение подделывается честным путём — файлом, который обвязка zsh и так читает:
`${METALTERM_RC:-$HOME/.metaltermrc}` (`pty.rs`, `zsh_interactive_wrapper`). Настоящий zsh,
настоящая интеграция, настоящие метки OSC 133 — отличается только высота приглашения.

| приглашение | прогонов | прошло | упало |
| --- | --- | --- | --- |
| одна строка (`❯ `) | 20 | **20** | 0 |
| пять строк (4 печатных + `❯ `) | 20 | 0 | **20** |

Ноль против двадцати, а не 4/20 против 11/20, — механизм детерминирован, как и требует
раздел 4 плана. В обоих прогонах зонд действительно строился (`mt-gpu: grid font …` в выводе);
ни одного пропуска.

### Что показали три числа в точке падения

Совет был снять их **до** правки, и он оказался решающим:

```
B1 fresh: rows 27 content 4 cursor (0,4) history 0 applied 0 position 0.000 blank 22.00 fill 0
```

- `position 0.000` — **прокрутка щель не съедала**. Механизм #63 (`feed_anchor_shift` вычитает
  `scroll.position()`, а тот растёт и от прокрутки, и от `follow_history`) здесь **не работал
  вовсе**. Если бы правку сделали не глядя, воспроизведение #63 было бы списано в константу.
- `blank 22 = rows 27 − used 5`, где `used = max(content 4, cursor_row 4 + 1) = 5`. Ровно то,
  что §5 и предписывает: щель — это весь остаток над живым экраном.

Утверждение требовало `22 > 23`. Якорь был прав, тест — нет.

Диагностика прошлой сессии («после `clear` живого содержимого ~5 строк вместо ~1») сходится с
этим числом с другой стороны. Прямо прогон разработчика тут не наблюдался — воспроизведение
моделирует его высоким приглашением.

### Вторая половина дефекта: не только высота, но и время

Побочный замер, которого никто не ожидал: **в этом окружении оболочка не успевала сказать
ничего вообще** — `content 0` во всех четырёх контрольных точках, весь тест шёл 0.11 с.
Причина в обвязке: `FeedProbe::new` крутит `frames(90)` **без сна**, это меньше двадцати
миллисекунд, а настоящему zsh до первого приглашения нужно больше. То есть стартовое
состояние — «приглашение на экране» или «пустой экран» — решала машина, и приземлиться оно
могло посреди любого замера ниже.

### Чего этот заход **не** установил — читать до того, как считать B1 закрытым

Найдены и починены **две** хрупкости — высота приглашения и время его прихода. Какая из них
дала разработчику 20/20, **не установлено**, и выдавать одну за причину нельзя:

- Гонка 20/20 не даёт. Значит времени одного мало: нужны **оба** условия сразу — ребёнок
  успел, и приглашение вышло в четыре строки и больше.
- Откуда у разработчика четыре строки — **не объяснено**. `~/.metaltermrc` на машине нет, а
  `zsh_interactive_wrapper` ставит `PROMPT='❯ '` безусловно и **после** того, как этот файл
  прочитан. Кандидат, который стоит проверить первым: `$SHELL`, не являющийся zsh. У bash и
  fish интеграция идёт другим маршрутом (`ENV`-обёртка, `XDG_DATA_DIRS`) и собственный
  конфиг пользователя там читается — вместе с темой приглашения.
- Прогон разработчика ни разу не наблюдался напрямую. Единственная улика в его пользу —
  замер прошлой сессии `content_rows ≈ 5`, и он указывает на высоту. Но там же записано
  «вместо ~1», то есть приглашение у него было **однострочным** — а значит пять строк после
  `clear` могли быть и не приглашением вовсе, а поздним выводом самой оболочки.
- **Падающей конфигурации больше нет ни в какой форме.** Проверено парой: старое
  утверждение в master и новое в ворктри, оба прогона зелёные — и у агента (4.78 с / 0.37 с),
  и у разработчика (4.47 с / 0.36 с). То есть **правка симптом не лечила**: к 2026-08-15 он
  перестал воспроизводиться сам. Что изменилось в окружении — не установлено, и гадать
  дальше значило бы нарушать правило 2. (Оговорка: прогоны разработчика пришли из сессии
  агента, различить их с моими по числам нельзя.)

**Почему это не мешает считать правку верной.** Новая форма читает живой экран, а не
предполагает его, поэтому одинаково верна и при высоком приглашении, и при поздних пяти
строках. Единственное, что осталось перепроверить, — соседнее утверждение
`applied_scroll_lines == 0` после `clear`: не свяжет ли поздний вывод экран с историей
обратно. Не свяжет — `history_joins_screen` возвращается в `true` **только** при укладке
строки в историю (`screen.rs:1241`), то есть при прокрутке экрана, а пять строк на
двадцатипятистрочном экране её не вызывают.

Если симптом когда-нибудь вернётся — команда, с которой начинать, и что прислать:

```bash
cargo test -p mt-gpu --lib -- --nocapture --exact renderer::tests::the_anchor_fills_with_history_but_not_after_a_clear
```

строку `mt-gpu: grid font …` (без неё прогон — пропуск, а не проход) и строку `the feed is
off the dock`, которая печатает все числа сразу. Это была бы третья причина.

---

## B4 — OSC 8 доходит до ячейки (2026-08-15)

Ссылка теперь живёт **на ячейке**, а не только в парсере: id едет вместе с ячейкой ровно
как комбинирующий знак, поэтому переживает перенос строки, уход в историю и ресайз, а клик и
⌘-наведение получают, что подсветить.

### Выбор представления, и число, которое его решило

Три варианта, и разделяет их не память, а **реflow**:

| вариант | цена на строку истории | что делает rewrap |
| --- | --- | --- |
| `Option<Arc<str>>` в ячейке (так у alacritty) | 8 Б на **каждую ячейку** сетки | едет само |
| список спанов на строку | 16 Б | **пересчитывать**: rewrap режет и склеивает строки |
| **id на ячейку в ленивом параллельном массиве** | 0 Б (см. ниже) | едет само |

Взят третий. Два байта на ячейку в массиве, который выделяется только при первой ссылке:
сессия без OSC 8 платит **ноль** — закреплено `a_session_without_links_allocates_nothing_for_them`.

### Ноль байт на строку истории — потому что сначала убрали толстый указатель

Прямое добавление поля `Option<Box<[LinkId]>>` в `HistoryLine` стоило бы **+16 Б на строку**
(толстый указатель), то есть +160 КБ на полном скроллбэке, и платили бы их все строки, а
ссылок нет почти нигде. Поэтому **отдельной правкой перед B4** обе побочные таблицы убраны за
один *тонкий* указатель `Option<Box<LineExtras>>`:

| | было | стало |
| --- | --- | --- |
| `HistoryLine` | 40 Б | **32 Б** |
| 10 000 строк истории | — | **−80 КБ** |
| поле для ссылок | +16 Б/строку | **0** |

Лишнее разыменование при этом — **на строку, не на ячейку**: `LineRef` берёт срез один раз
при постройке. Закреплено `the_history_line_header_stays_this_wide`.

Правка сделана и проверена **до** B4 и отдельно от неё: перемешать перенос хранения с новой
возможностью значит лишить обозримости обе.

### Одна пара, которая едва не разошлась молча

Побочных массива теперь два, и лечится это тем, что помощники берут **оба сразу** —
`clear_side`, `clear_side_range`, `side_copy_within`. Забыть один физически нельзя.

Но одно место осталось вне помощников, и оно немедленно сломалось: `write_reflowed_row`
укладывал обратно знаки и **не укладывал ссылки**, а `reflow` перед этим обнуляет оба
массива. Симптом — худший из возможных: текст после ресайза возвращается безупречным, все
ссылки на экране мертвы, и таблица URI в модели их по-прежнему перечисляет, так что ничто
нигде не жалуется. Найдено зондом (`table len 1, storage 0`), а не рассуждением. Закреплено
`a_hyperlink_survives_the_resize_that_rewraps_its_line`, и тест проверен инъекцией: с
вернувшимся багом падает на «the rewrap dropped the link off the first row».

Это третий случай подряд, когда парная константа или парный массив — главное в задаче, а не
деталь. Ср. B2.

### Почему id не переиспользуются

`MAX_LINKS = 16 384`, и по достижении потолка новая ссылка просто не становится кликабельной.
Альтернатива — переиспользовать id — означала бы, что клик по тексту, лежащему на экране час,
открывает **чужой адрес**. Потолок, который перестаёт добавлять, — предел; потолок, который
переиспользует, — дефект. Худший случай по памяти ~1.3 МБ URI, и платит его только сессия,
которая столько ссылок действительно открыла.

Дедуп по URI обязателен и стоит `HashMap<Arc<str>, u16>`: без него программа, выводящая одну
и ту же ссылку тысячу раз, съедает потолок повторами, а не разнообразием.

### Приоритет над сканером — и зачем он

Явный OSC 8 старше найденного сканером URL, и это не оптимизация: **видимый текст ссылки
вообще не обязан быть адресом.** `\e]8;;https://…\aclick here\e]8;;\a` — «click here» проза,
и терминал, умеющий только сканировать текст, эту ссылку открыть не может в принципе.
Сквозной тест на этом и построен: `an_osc_8_hyperlink_is_clickable_though_its_text_is_not_a_url`.

Попутно: невалидный UTF-8 в URI **закрывает** ссылку, а не открывает её на строке с U+FFFD
вместо байтов — это уже не тот адрес, который кто-то написал.

### Пределы

- Атрибуты `id=` в OSC 8 не разбираются: два разрыва одной логической ссылки — две записи в
  таблице. Видимой разницы нет, кроме лишней записи.
- Ссылка не участвует в выделении и копировании — ⌘C по-прежнему берёт видимый текст.
- Оракулом не сверялось: у `rio` и `wezterm` ссылка тоже в ячейке, но читателя для неё в
  оракуле нет. Это ось для потока A, если она когда-нибудь понадобится.

---

## A9, вторая половина — спека OSC 133 для `C`, `D` и границ блоков (2026-08-15)

✅ **Сделано, и нашло настоящий дефект — как и первая половина, где спека DECRQM нашла `?12`.**

Здесь эталона нет по устройству, и это записано в A6: у `rio` маркеров нет вовсе, у
`wezterm` умолчание совпадает с помеченным состоянием. Спросить некого, поэтому свидетелем
может быть только спецификация.

**Инвариант, который она даёт, — порядок.** `A` открывает промпт, `B` его закрывает и
начинает ввод, `C` начинает вывод, `D` завершает команду. Значит внутри одного блока четыре
точки не могут идти назад.

**Не держался.** Шелл сообщает каждый маркер там, где в этот момент стоит курсор, а программа
может перерисовать экран вверх перед тем, как оболочка скажет «команда закончилась» — TUI,
восстанавливающий экран, `tput cuu`, что угодно. Замер до правки:

```
finished SemanticPoint { line: 3 } при output SemanticPoint { line: 11 }
```

Блок закончился на восемь строк выше, чем начался его вывод. Любой потребитель, меряющий от
`output_start` до `finished_at`, читает перевёрнутый диапазон.

**Правка:** каждый следующий маркер держится на полу из самой дальней точки блока
(`CommandBlock::furthest`). `SemanticPoint` при этом намеренно **не** получает `Ord` —
это координата, и общий порядок на ней приглашал бы сравнивать точки с разных экранов, где
ответ бессмыслен.

**Порядок работы здесь правильный, и это стоит отметить:** тест написан и **измерил
нарушение до** правки, а не подтвердил её после. Оракул на 2000 сидах не дрогнул — строк
промпта 4524, наших багов 0, `28 passed; 0 failed`.

---

## B5 — атрибуты пера на стёртой ячейке (2026-08-15)

✅ **Сделано, и граница правила найдена замером, а не рассуждением.** Прокрутка перо несёт,
стирание — нет.

### Первая попытка была неверной, и это существенная часть записи

Предполагалось по записи A1 (находка 2): «оба эталона несут и фон, и флаги», 15196 ячеек на
2000 сидах. Правка провела атрибуты пера через всё, куда дотягивается стирание —
`erase_cells`, `scroll_up`, `scroll_down`, `insert_cells`, `delete_cells`.

| величина, 2000 сидов | база | атрибуты **везде** | только **стирание** | только **прокрутка** |
| --- | --- | --- | --- | --- |
| `attrs`: **наших багов** | 0 | 13296 | **13296** | **0** |
| `attrs`: известных | 15096 | 10532 | 15096 | **10532** |
| `attrs`: односторонних | 177699 | 177699 | 177699 | 177699 |

Третий и четвёртый столбцы — весь смысл. Правка делала **два разных дела разом**, и оракул,
запущенный на каждой половине отдельно, разделил их начисто: **все 13296 наших багов даёт
путь стирания, все 4564 исправления даёт путь прокрутки.** Ни одна половина из другой не
выводится.

Форма ошибки на пути стирания одна: у нас `underline: true`, у обоих эталонов `false`.
То есть исходная запись была **шире правды** — ровно как описание B2, и поправил её тот же
приём: замер вместо прочтения.

### Правило, как оно записано в коде

`Pen::blank` отдаёт перо целиком, а `Screen` решает, какой примитив его удерживает:
`scroll_up`/`scroll_down` передают `Blank` как есть, `erase_cells`, `insert_cells` и
`delete_cells` зовут `Blank::background_only()`. Граница названа в одном месте — в доке
`background_only`, — а не размазана по вызовам.

`Blank::new` маскирует на входе, поэтому структурный бит (`WIDE`, `WIDE_TRAIL`,
`CURSOR_CELL`, `DEFAULT_FG`) не пролезет: `ATTR_MASK` их содержит, и переиспользовать его
здесь было бы очевидной перекоррекцией. Гейт — `a_blank_cannot_inherit_a_structural_bit`.

### Три теста, и один из них умеет краснеть

- `a_row_scrolled_in_under_an_underlining_pen_is_underlined` — сама правка. **Проверен
  инъекцией:** вернуть `background_only()` в путь прокрутки — падает.
- `an_explicit_erase_carries_the_pens_background_but_not_its_underline` — сторож на те 13296.
  Перо задаёт **и фон, и подчёркивание** намеренно: `Screen::cell` отдаёт `None` для ячейки
  без глифа, фона и декорации, поэтому под голым подчёркиванием смотреть было бы не на что и
  утверждение проходило бы при любом коде.
- `a_blank_cannot_inherit_a_structural_bit` — против перекоррекции.

### Контроль вёрстки, который стоил бы дороже всего, если бы его не было

`Cell::occupies_row` считает пустую ячейку содержимым, если у неё есть фон **или**
подчёркивание, а `content_rows` кормит нижний якорь и полосу дока. То есть B5 умеет двигать
вёрстку, **не двигая ни одного видимого знака** — диффом сетки такое не ловится, а
пользователь видит прыжок дока.

Базовая линия по девяти фикстурам корпуса E2 снята **до** правки: 39, 30, 33, 29, 30, 23, 30,
29, 29. После — те же числа, дамп побайтово тот же. Радиус пуст. Но знать это заранее было
нельзя: параллель с уже переносимым фоном ничего не доказывает, потому что ветка флагов на
въезжающих строках до правки не срабатывала никогда.

### Что осталось

Известных расхождений на оси `attrs` остаётся **10532**, и это не B5. Что за ними — не
разобрано; браться за них следует тем же приёмом, что сработал здесь: разделить гипотезу
пополам и дать оракулу измерить каждую половину отдельно.

**Контроль, который стоил бы дороже всего, если бы его не было.** Перед правкой снята
базовая линия `content_rows()` по девяти фикстурам корпуса E2 — 39, 30, 33, 29, 30, 23, 30,
29, 29 — потому что `Cell::occupies_row` считает пустую ячейку содержимым, если у неё есть
фон **или** подчёркивание, а `content_rows` кормит нижний якорь и полосу дока. То есть B5
умеет двигать вёрстку, не двигая ни одного видимого знака. После правки дамп корпуса оказался
**побайтово тем же**: на реальных программах эта ветка не срабатывает вовсе. Радиус пуст, но
знать это заранее было нельзя — параллель с уже переносимым фоном ничего не доказывает,
потому что ветка флагов на въезжающих строках сегодня не срабатывает никогда.

---

## B3 — `CSI K` на колонке отложенного переноса (2026-08-15)

**Симптом воспроизведён и закреплён; выбор — за пользователем, и поведение не менялось.**

### Что происходит, в пяти байтах

`EL 0` стирает от `t.col` до конца строки (`term.rs`, ветка `'K'`). При отложенном переносе
курсор по DEC STD 070 остаётся на **последней колонке**, а не уходит на следующую строку.
Значит программа, заполнившая строку ровно и следом сказавшая `CSI K`, теряет знак, который
только что напечатала:

```
Term::new(5, 3);  "abcde"   → курсор (4, 0), перенос отложен
"\x1b[K"                    → строка становится "abcd "
```

Закреплено `erase_to_end_of_line_takes_the_deferred_wrap_column_with_it`. Тест намеренно
описателен: он говорит, что мы делаем сегодня, а не что следует делать.

### Почему это решение, а не баг

| | |
| --- | --- |
| спецификация | DEC STD 070 — **мы правы**, курсор на `cols-1`, стирание идёт от него |
| alacritty | ушли от этого сознательно, PR #6624, по жалобе #6159 |
| kitty, konsole | делают как alacritty |
| цена расхождения | **все 171 расхождение с `rio` на 2000 сидах сводятся к этому одному правилу** — это наше единственное существенное несогласие со зрелым движком |

То есть выбор ровно такой: остаться конформными и одному из наших пользователей однажды
покажется, что терминал съел букву, — или отступить вслед за тремя самыми используемыми
терминалами и разойтись со стандартом, который сами же цитируем в трёх местах.

### Ghostty и Warp — замерены на установленных сборках (2026-08-15)

Вопрос пользователя: «как делают Warp и Ghostty?» Исходника ни того, ни другого локально
нет — `libghostty-vt-sys` зигово-си'шный исходник не вендорит, Warp закрыт, — поэтому мерено
поведение **поставляемых сборок**, зондом `elprobe.sh`: строка заполняется ровно по ширине,
последний знак `#`, затем `CSI K`.

Зонд несёт **положительный контроль на сам инструмент**, без него результат ничего не значил
бы (правило раздела 4):

| строка | что делает | что доказывает |
| --- | --- | --- |
| 1 | полный ряд, стирания нет | `#` виден в последней колонке вообще |
| 2 | полный ряд, `CSI D` **потом** `CSI K` | `K` доходит и стирает — и **перенос отложен**: будь он уже выполнен, курсор стоял бы в колонке 0 следующей строки, `CSI D` был бы пустышкой, и `#` уцелел бы |
| 3 | полный ряд, сразу `CSI K` | искомое |

Результат — обе сборки прошли оба контроля и обе **сохранили знак**:

| движок | контроль 1 | контроль 2 | тест | вывод |
| --- | --- | --- | --- | --- |
| Ghostty (`TERM=xterm-ghostty`, 80 кол.) | `#` есть | `#` стёрт | **`#` есть** | стирает с `col + 1` |
| Warp (`TERM=xterm-256color`, 80 кол.) | `#` есть | `#` стёрт | **`#` есть** | стирает с `col + 1` |

Контроль 2 даёт больше, чем задумывалось: обе сборки **переносом не пренебрегают** — курсор
у них остаётся на последней колонке, как по DEC STD 070. То есть расхождение не в семантике
переноса, а в том, что `EL` намеренно выделен в особый случай. Это не небрежность.

**Чего этот замер не устанавливает:** он про наблюдаемое поведение, а не про намерение. Для
alacritty намерение доказано PR #6624; для Ghostty и Warp исходника под рукой нет, и
утверждать «они решили так сознательно» по выводу нельзя (правило 2 раздела 0).

**Счёт после этого замера — 7 против 1**, и четверо из семи проверены прямо, а не по
переписке: rio и wezterm (оракул, 2000 сидов), Ghostty и Warp (зонд выше); kitty, konsole и
alacritty — по источникам. Аргумент «так делает только rio» был снят ещё в A8; теперь снят и
аргумент «мейнстрим неаккуратен, а мы точны»: **Ghostty — самый спекоориентированный из
современных движков, и он тоже отступает**, а Warp — ближайший конкурент, от которого к нам
и приходит пользователь.

Снимки: `scratchpad/ghostty_zoom.png`, `scratchpad/warp_zoom.png`. Warp мягко переносит
строку по ширине окна, поэтому `#` там садится на строку-продолжение — на чтение это не
влияет, вопрос ровно в том, есть `#` после прочерков или нет.

### Решение принято 2026-08-15: отступаем вслед за экосистемой

Пользователь, увидев замер по Ghostty и Warp: **«делаем как делают топ аппы тогда»**.
Рекомендация была та же: программы пишутся и проверяются против того, что делают kitty,
alacritty и Ghostty, пропавший знак видит пользователь, а конформность — никто.

**Правка.** `crates/mt-core/src/term.rs`, ветка `'K'`: при `wrap_pending` стирание начинается
с `(col + 1).min(cols)`, то есть колонку отложенного переноса не трогает. `EL 1` и `EL 2` не
менялись и меняться не должны — `EL 1` уже стирает `0..col+1`, что при `col == cols-1` и есть
вся строка, а `EL 2` от курсора не зависит вовсе.

**Проверка была пререгистрирована и сошлась.** Обещано: 171 расхождение с `rio` (177 в
трёхстороннем прогоне) обязано обнулиться, иначе причина названа неверно.

| величина, 2000 сидов | до | после |
| --- | --- | --- |
| `consensus`: известных расхождений | 177 | **0** |
| `consensus`: односторонних | 0 | **0** |
| `consensus`: наших багов | 0 | **0** |
| `attrs`: односторонних (rio ≠ wezterm между собой) | 177699 | 177699 |
| `attrs`: известных | 15196 | **15096** |

Сырой вывод cargo (не сводка RTK — см. раздел 4 плана): `28 passed; 0 failed; 13 ignored`.
`mt-core` отдельно: `508 passed; 0 failed`.

**Про сдвиг на 100 в строке `attrs`, чтобы он не всплыл потом загадкой.** Направление то,
которое правка и предсказывает: клетка на колонке отложенного переноса больше не стирается,
значит перестаёт нести фон-без-флагов — подпись, по которой её считали «известной». Число
15196 записано в этом файле и в плане независимо, так что на опечатку не спишешь: сдвиг
настоящий. Чего **не** сделано: не разложено, какая именно из подписей внутри `attrs`
потеряла эти 100 — счётчик один на всю ось. Односторонние не дрогнули, наших багов ноль.

**Тесты, которые перевернулись** (оба были описательными — «что делаем сегодня»):
`erase_to_end_of_line_takes_the_deferred_wrap_column_with_it` →
`erase_to_end_of_line_spares_the_deferred_wrap_column` (`term.rs`), и
`erase_to_right_at_the_deferred_wrap_column_is_a_known_divergence` →
`..._now_agrees_with_rio` (`mt-oracle`). К первому добавлен
`erase_to_end_of_line_still_takes_the_cursor_column_mid_row` — сторож на очевидную
перекоррекцию: щадить колонку курсора безусловно значило бы сломать любую обычную
перерисовку, и ни одно утверждение выше этого бы не заметило.

> Примечание для читателя: два подраздела ниже — «Правка: два утверждения вместо двух
> констант» и «Инъекции — обе половины» — относятся к **B1** (якорь, `assert_on_the_dock`,
> `settle_shell`), а не к B3. Они лежат здесь по недосмотру прежней сессии.

### Правка: два утверждения вместо двух констант

1. `assert_on_the_dock` — §5 без константы: `gap == rows − used_rows`, где `used_rows`
   **читается**, а не предполагается. Годится при любой высоте приглашения.
2. `settle_shell` — ждать, пока число строк живого экрана перестанет меняться, вместо
   девяноста неспящих кадров. Стартовое состояние становится одним, и это то самое, про
   которое §5.

### Инъекции — обе половины

| инъекция | старая форма | новая форма |
| --- | --- | --- |
| якорь **на строку короче** (`saturating_sub(used_rows + 1)`) | **проходит** (23 > 21) | падает: «23.00 blank rows over 1 live of 25, so 1.00 rows went somewhere else» |
| якорь выключен целиком | падает | падает: «0.00 blank rows over 1 live of 25» |

Первая строка — весь смысл правки: новая форма **строго сильнее**, а не мягче. Прежний зазор
в четыре строки пропускал настоящую поломку якоря.

После правки: 20/20 на одностроч­ном приглашении, 20/20 на пятистрочном, 20/20 на штатном.
Воркспейс — 1568 тестов, 0 падений.

### Чего это **не** закрывает

**#63 остаётся открытым.** Он про то, что `feed_anchor_shift` вычитает `scroll.position()`, не
различая прокрутку пользователя и компенсацию `follow_history`; здесь `position` был нулём во
всех измеренных случаях, так что этот тест данного механизма не касается и воспроизведением
#63 **не является** — вопреки тому, что записано в строке B1 плана. Адрес прежний: поток C, C1.

## B6 — номер строки под кареткой после перевёртки (2026-08-16)

**Вопрос.** `a_regrid_keeps_the_scrollback_and_the_line_under_the_caret` (`mt-gpu`) краснел
на раннере `128 vs 127` — три прогона `gate` подряд, одно и то же число. Разбор показал,
что утверждение требовало неизменности **абсолютного** номера строки каретки после
перевёртки, а модель его сознательно перенумеровывает (`TermState::resize` передаёт в
`remap_absolute_lines` старый и новый номер как два разных). Свои тесты это подтвердили,
но самопроверка не может ответить, **та ли это перенумерация**, что у всех остальных.

**Ось.** Единственная величина, которую про перевёртку умеют назвать все пять движков и
из которой сделан наш абсолютный номер: **сколько строк буфера лежит над кареткой** —
история плюс её собственная строка. Сравнивается не значение, а **приращение** через
resize, поэтому разница в хвостовых пустых строках (та самая, из-за которой rio в A4 нёс
на строку больше) в ответ не попадает: она ниже каретки.

**Два случая, сетка 20×8 → 12×8.** Строка в 16 колонок — одна строка при 20 и две при 12,
то есть перенос стоит ровно `+1`; и контрольный случай, где переворачивать нечего.

| случай | наш | rio | wezterm | alacritty | qwertty | стоит |
| --- | --- | --- | --- | --- | --- | --- |
| одна строка не влезает | **+1** | +1 | +1 | +1 | +1 | +1 |
| переворачивать нечего | **+0** | +0 | +0 | +0 | +0 | +0 |

Единогласно, без односторонних. Версии, против которых вердикт получен: `rio-vt` 0.5,
`wezterm-term` `fe3006ae`, `alacritty_terminal` 0.26.0, `qwertty-term-vt` 0.4.0.
Родословных три, а не четыре: `alacritty` — предок
`rio-vt`, и согласие форка с родителем самостоятельным свидетельством не считается.
Ось добавляет **`qwertty`** — движок архитектуры ghostty со своей перевёрткой
(`pagelist/reflow.rs`), не родственный остальным трём.

**Тест умеет краснеть.** Обратная инъекция в `Screen::reflow` (ветка `map.point` теряет
строку): наш `+0` против их `+1` и наш `-1` против их `+0` — все четыре эталона встают
против нас в обоих случаях, приговор выносится.

**Чего это не устанавливает.** Только величину сдвига каретки по буферу. Что по этому же
сдвигу правильно переехали **потребители** абсолютных номеров — семантические блоки,
инлайн-объекты, `high_line`, якорь просмотра, выделение — здесь не измерено; проверено
лишь, что каждого из них resize обрабатывает.

## B7 — каретка на строке, которая кончается ровно по новой ширине (2026-08-16)

**Как нашли.** Не рассуждением: `gate` уронил `a_regrid_keeps_the_scrollback_and_the_line_under_the_caret`
на раннере, `"" против "…:~ runner$"`. Имя хоста раннера — 61 знак, приглашение с ним
**72 колонки**: одна строка при 81, две при 71.

**Дефект.** Перевёртка срезает хвостовые пробелы с последней физической строки логической
линии (`rewrap`, `last_len`). У приглашения последний знак — пробел, и после среза линия
становится ровно 71 колонку: помещается в строку целиком, **флаг переноса не ставится**,
две половины перестают быть одной линией. Обратное расширение окна склеить их уже не может,
и каретка навсегда остаётся строкой ниже своего приглашения. Пользовательская форма: сузил
окно, вернул назад — приглашение сломано.

**Замер, пять движков, 81 → 71 → 81.** Где каретка после возврата:

| случай | наш (до) | rio | alacritty | qwertty | wezterm |
| --- | --- | --- | --- | --- | --- |
| последний знак печатный | (72,0) | (72,0) | (72,0) | (72,0) | (72,0) |
| последний знак пробел | **(1,1)** | (72,0) | (72,0) | (72,0) | **(1,1)** |

**Вердикт вынесен по большинству, а не по единогласию, и это осознанный отход от правила
остальных осей.** Свидетели разошлись 3:1; «только когда согласны все» оставило бы случай
без хозяина навсегда. Двое из трёх — одна родословная (`rio-vt` — форк alacritty), так что
по родословным счёт 2:1; оба счёта дают один ответ, поэтому отход здесь ничего не стоит.
Версии: `rio-vt` 0.5, `wezterm-term` `fe3006ae`, `alacritty_terminal` 0.26.0,
`qwertty-term-vt` 0.4.0.

**Правка.** Пробелы **за кареткой не хвостовые**. `rewrap` получает позицию каретки и не
срезает ими содержимое её собственной логической линии; а строка, продолжающая перенос,
попадает в источники перевёртки, даже если в ней один пробел — иначе линия на возврате
оказывается на колонку короче себя. Обе половины нужны: первая сохраняет флаг при сужении,
вторая склеивает при расширении.

**Держат:** `a_prompt_that_ends_exactly_at_the_new_width_comes_back_when_it_widens`
(`term.rs`) и ось выше. Обе краснеют, если правку убрать.

**Чего это не устанавливает.** Промежуточное состояние (каретка при 71 колонке) здесь не
сверялось: наши читатели дают для rio и alacritty `(1,0)` против `(1,1)` у остальных, и это
похоже на вопрос к читателю, а не к движкам. Вердикт вынесен по состоянию **после
возврата**, которое читается одинаково у всех пятерых.
