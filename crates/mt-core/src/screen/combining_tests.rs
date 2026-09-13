use super::*;

const FG: u32 = 0xffff_ffff;

fn screen() -> Screen {
    Screen::new(10, 3, FG)
}

#[test]
fn a_combining_mark_attaches_to_the_preceding_cell() {
    let mut s = screen();
    s.put(0, 0, 'e', FG, 0, 0, 100);
    s.add_combining(0, 0, '\u{0301}');

    let cell = s.cell(0, 0).unwrap();
    assert_eq!(cell.ch, 'e');
    assert_eq!(cell.marks[0], '\u{0301}');
    assert_eq!(s.cell(1, 0), None, "a mark must not claim a column");
}

#[test]
fn a_second_mark_stacks_on_the_first() {
    let mut s = screen();
    s.put(0, 0, 'a', FG, 0, 0, 100);
    s.add_combining(0, 0, '\u{0323}');
    s.add_combining(0, 0, '\u{0302}');

    let cell = s.cell(0, 0).unwrap();
    // Written as a prefix rather than a whole-array literal: the array is `MAX_MARKS`
    // wide, and pinning its width here made the constant unmovable for a reason that
    // has nothing to do with what this test is about — that a second mark stacks after
    // the first instead of replacing it.
    assert_eq!(cell.marks[..2], ['\u{0323}', '\u{0302}']);
    assert!(
        cell.marks[2..].iter().all(|c| *c == '\0'),
        "only two were added"
    );
}

#[test]
fn overwriting_a_cell_drops_the_marks_it_carried() {
    let mut s = screen();
    s.put(0, 0, 'e', FG, 0, 0, 100);
    s.add_combining(0, 0, '\u{0301}');
    s.put(0, 0, 'e', FG, 0, 0, 200);

    assert_eq!(
        s.cell(0, 0).unwrap().marks[0],
        '\0',
        "a rewrite must not inherit the old cell's accents"
    );
}

/// **`R4c-02`'s refusal, measured — the predicate was not widened.** Making a marked
/// space visible is a question about what *draws*; making it "occupy" its row is a
/// question about where a line's content **ends**, which is the reflow and scrollback
/// boundary and `R2x-02`'s subject. The fix is at `GridSource::cell` and not in
/// `Cell::occupies_row` precisely so this stays true, and the oracle cannot see the
/// difference — a row of text renders a reported blank and an unreported one identically.
///
/// So it is pinned here: the accessor reports the marked space, and the line's extent does
/// not know about it. Widen `occupies_row` and this reddens while `b3_…` stays green.
#[test]
fn a_marked_trailing_space_does_not_extend_the_line() {
    let mut s = screen();
    s.put(0, 0, 'a', FG, 0, 0, 100);
    s.put(1, 0, ' ', FG, 0, 0, 100);
    s.add_combining(1, 0, '\u{0301}');

    assert_eq!(
        s.cell(1, 0).map(|c| c.marks[0]),
        Some('\u{0301}'),
        "the accessor must report the marked space — that is R4c-02"
    );
    assert_eq!(
        s.row_content[0], 1,
        "the marked space was counted as this line's content; the predicate was widened"
    );
    assert_eq!(
        s.content_rows(),
        1,
        "the marked space moved the buffer's content extent"
    );
    let at = s.row_start(0);
    let cells = &s.cells[at..at + usize::from(s.cols)];
    let trimmed = trim_trailing(cells, Some(&s.marks[at..at + usize::from(s.cols)]));
    assert_eq!(
        trimmed.len(),
        2,
        "the marked space was cut out of history's trimmed tail; that is `R3e-01`, and \
         both witnesses keep it"
    );
}

#[test]
fn a_wide_margin_spacer_is_retained_only_by_history_compaction() {
    let mut cells = vec![Cell::blank(FG); 5];
    cells[0] = Cell::new('a', FG, 0, 0, 0, false, true);
    cells[4] = Cell::wide_spacer(FG);

    assert!(
        !cells[4].occupies_row(),
        "layout provenance changed the live visible-content boundary"
    );
    assert_eq!(
        content_len(&cells, None),
        5,
        "history compaction trimmed the continuity marker at the wide margin"
    );
    assert_eq!(trim_trailing(&cells, None).len(), 5);
}

/// **The rewrap keeps a marked trailing space — `R3f-04`, fixed by `R3g`.** This test
/// asserted the wrong state deliberately until then, in the shape Pass 2's defect tests
/// use: the suite stayed green while the defect stood and this reddened when it was fixed.
/// It did (`left: 2, right: 1`), and the assertions below are its inversion.
///
/// `trim_trailing` has two production callers reached by different routes: `push_history`
/// when a line scrolls off the top, and the reflow push at `:1441` when a resize rewraps
/// the buffer. `R3e-01` fixed the rule for both, and **the reflow push was inert**: the
/// rewrap computed each logical line's last column with its own inline copy of the content
/// rule, which could not see a mark either, so the column was gone before `trim_trailing`
/// was called and the marks array arriving there was all `NO_MARKS`. Measured, not
/// reasoned: the row reaching history read `cells ['a']` with ten empty mark slots, while
/// the same rewrap with the mark on a *non-trailing* cell kept it — so reflow's marks copy
/// worked and it was specifically the last-column extent that failed.
///
/// The fix is in `rewrap`'s own extent computation, at the site that has the marks in
/// hand, and it adds **only** the mark dimension: `content_len` is not called there,
/// because `occupies_row` counts four attribute flags this predicate does not and sharing
/// it would widen the rewrap's extent along all of them. `R3g-01` carries that divergence.
#[test]
fn a_rewrap_keeps_a_marked_trailing_space_r3f_04() {
    let mut s = Screen::new(10, 3, FG);
    s.put(0, 0, 'a', FG, 0, 0, 100);
    s.put(1, 0, ' ', FG, 0, 0, 100);
    s.add_combining(1, 0, '\u{0301}');
    s.write_row(1, "second", 100);
    s.write_row(2, "third", 100);

    // Three rows of content laid back down on one live row: the first two go to history
    // through the reflow push, not through `push_history`.
    s.reflow(10, 1, (0, 2), None, 0, ViewAnchor::TopLine);

    let line = s
        .history
        .front()
        .expect("the marked row never reached history");
    assert_eq!(
        line.cells.len(),
        2,
        "the rewrap dropped the marked trailing space again — that is `R3f-04` back, and \
         the extent is computed in `rewrap`, not in `trim_trailing`"
    );
    // Read as a prefix rather than a whole-array literal, for the reason
    // `a_second_mark_stacks_on_the_first` gives: the array is `MAX_MARKS` wide and
    // pinning that width here would make the constant unmovable for no reason of ours.
    assert_eq!(
        line.marks_slice().map(|m| m[1][0]),
        Some('\u{0301}'),
        "the column survived without its mark — a third state, neither the defect nor the fix"
    );
}

/// **The rewrap keeps ink on a trailing space, and keeps the cursor out of it — `R3g-01`.**
///
/// The asymmetry `R3g` filed and `R3h` measured: `Cell::occupies_row` counts
/// `OVERLINE | UNDERLINE | STRIKE | CURSOR_CELL | WIDE_TRAIL`, `rewrap`'s own extent
/// counted `WIDE_TRAIL` alone, so an underlined trailing space was content on the way
/// into history through `trim_trailing` — measured, `len 2`, `['a', ' ']` — and was
/// dropped on the way through a resize, which stored `['a']`. One question, two paths,
/// two answers, exactly `R3f-04`'s shape one axis over.
///
/// **Four flags, four decisions, and this test is where three of them are pinned.**
/// `OVERLINE`, `UNDERLINE` and `STRIKE` are ink drawn on a blank and are added; the
/// witnesses keep all three through a shrink-and-grow (`semantics.rs`'s
/// `r3h_…` reads them, wezterm alone for overline). `CURSOR_CELL` is **not** — `:255`
/// records that it belongs to the cursor's position rather than the pen, a row on its
/// way into history carries no cursor, and `rewrap`'s `cursor` parameter already holds
/// the trailing blanks a live caret stands past. Its negative half is asserted below so
/// that a later blanket copy of `occupies_row`'s constant reddens rather than passing.
/// This test reads the **stored** history line, which is the rewrap's extent composed
/// with `trim_trailing`'s at `:1441`; the predicate on its own is read by
/// `reflow::tests::the_rewraps_extent_counts_ink_on_a_blank_and_not_the_cursor`, and the
/// two are separate tests because the composition hides any widening past `occupies_row`.
#[test]
fn a_rewrap_keeps_ink_on_a_trailing_space_r3g_01() {
    // The stored length of the row that reaches history through the *reflow push*, and
    // the flags the trailing column arrived with.
    let stored = |attrs: u16| -> (usize, u16) {
        let mut s = Screen::new(10, 3, FG);
        s.put(0, 0, 'a', FG, 0, 0, 100);
        s.put(1, 0, ' ', FG, 0, attrs, 100);
        s.write_row(1, "second", 100);
        s.write_row(2, "third", 100);
        // Three rows of content laid back down on one live row: the first two go to
        // history through the reflow push, not through `push_history`.
        s.reflow(10, 1, (0, 2), None, 0, ViewAnchor::TopLine);
        let line = s.history.front().expect("the row never reached history");
        (line.cells.len(), line.cells.get(1).map_or(0, |c| c.flags()))
    };

    for (name, flag) in [
        ("UNDERLINE", flags::UNDERLINE),
        ("STRIKE", flags::STRIKE),
        ("OVERLINE", flags::OVERLINE),
    ] {
        let (len, kept) = stored(flag);
        assert_eq!(
            len, 2,
            "{name} on a trailing space was trimmed out of the rewrap's extent — that is \
             `R3g-01` back. The extent is computed in `rewrap`, not in `trim_trailing`, and \
             the scroll path keeps this column"
        );
        assert!(
            kept & flag != 0,
            "{name}: the column survived without its ink — a third state, neither the \
             defect nor the fix"
        );
    }

    assert_eq!(
        stored(flags::CURSOR_CELL).0,
        1,
        "`CURSOR_CELL` widened the rewrap's stored extent. It is the one flag of \
         `occupies_row`'s four this predicate deliberately does not take (`:255`): a row \
         on its way into history has no cursor on it, and this reddening means the \
         constant was copied wholesale rather than decided"
    );
    // No `ITALIC` case here, and its absence is the measured one. This test reads the
    // *stored* line, which is this rewrap's extent composed with `trim_trailing`'s at
    // `:1441` — so a predicate widened past `occupies_row` cannot be seen from here at
    // all: injecting `flags::ITALIC` into `INK_ON_A_BLANK` leaves every assertion above
    // green. The flag-by-flag reading belongs where the composition does not reach it,
    // `reflow::tests::the_rewraps_extent_counts_ink_on_a_blank_and_not_the_cursor`.
}

/// **The shape the `R3f-04` fix newly reaches, and it is the routine one.** A history line
/// is stored trimmed of its blank tail while its marks array keeps the full width it was
/// written at, so every history row fed back into a second rewrap hands `rewrap` a marks
/// slice **longer than its cells**, and `last_len` — which that reader now feeds — is what
/// indexes `cells`. The bound there is a statement about which slice governs and not a
/// live fix: removing it reddens nothing, since `content_len` keeps every non-empty mark
/// inside the cells it kept. What this pins is the reachable half — a resize after a
/// resize still carries the mark.
#[test]
fn a_second_rewrap_reads_a_history_line_whose_marks_outlast_its_cells() {
    let mut s = Screen::new(10, 3, FG);
    s.put(0, 0, 'a', FG, 0, 0, 100);
    s.put(1, 0, ' ', FG, 0, 0, 100);
    s.add_combining(1, 0, '\u{0301}');
    s.write_row(1, "second", 100);
    s.write_row(2, "third", 100);
    s.reflow(10, 1, (0, 2), None, 0, ViewAnchor::TopLine);

    let line = s
        .history
        .front()
        .expect("the marked row never reached history");
    assert_eq!(line.cells.len(), 2, "the fixture is a trimmed line…");
    assert_eq!(
        line.marks_slice().map(<[Marks]>::len),
        Some(10),
        "…with a full-width marks array"
    );

    // The same buffer rewrapped again: that history line goes back in as a `SourceRow`
    // with 2 cells and 10 marks.
    s.reflow(6, 2, (0, 1), None, 0, ViewAnchor::TopLine);

    let line = s
        .history
        .front()
        .expect("history survived the second rewrap");
    assert_eq!(
        line.cells.len(),
        2,
        "the marked trailing space did not survive a second rewrap"
    );
    assert_eq!(line.marks_slice().map(|m| m[1][0]), Some('\u{0301}'));
}

#[test]
fn erasing_a_cell_drops_the_marks_it_carried() {
    let mut s = screen();
    s.put(0, 0, 'e', FG, 0, 0, 100);
    s.add_combining(0, 0, '\u{0301}');
    s.erase_cells(0, 0, 1, Blank::NONE);
    s.put(0, 0, 'o', FG, 0, 0, 200);

    assert_eq!(s.cell(0, 0).unwrap().marks[0], '\0');
}

/// Marks live in an array parallel to the cells, so every operation that moves a
/// cell has to move them too — otherwise an accent stays behind on the old row.
#[test]
fn marks_travel_with_their_cell_through_a_scroll() {
    let mut s = screen();
    s.put(0, 1, 'e', FG, 0, 0, 100);
    s.add_combining(0, 1, '\u{0301}');
    s.scroll_up(0, 2, 1, Blank::NONE);

    assert_eq!(s.cell(0, 0).unwrap().marks[0], '\u{0301}');
    assert_eq!(s.cell(0, 1), None, "the source row was blanked");
}

#[test]
fn marks_travel_with_their_cell_through_an_insert() {
    let mut s = screen();
    s.put(0, 0, 'e', FG, 0, 0, 100);
    s.add_combining(0, 0, '\u{0301}');
    s.insert_cells(0, 0, 2, Blank::NONE);

    assert_eq!(s.cell(2, 0).unwrap().marks[0], '\u{0301}');
    assert_eq!(s.cell(0, 0), None);
}

#[test]
fn marks_travel_with_their_cell_through_a_delete() {
    let mut s = screen();
    s.put(3, 0, 'e', FG, 0, 0, 100);
    s.add_combining(3, 0, '\u{0301}');
    s.delete_cells(0, 0, 2, Blank::NONE);

    assert_eq!(s.cell(1, 0).unwrap().marks[0], '\u{0301}');
}

#[test]
fn marks_survive_a_resize_that_keeps_the_cell() {
    let mut s = screen();
    s.put(1, 1, 'e', FG, 0, 0, 100);
    s.add_combining(1, 1, '\u{0301}');
    s.resize(8, 3);

    assert_eq!(s.cell(1, 1).unwrap().marks[0], '\u{0301}');
}

/// The parallel array costs nothing until a mark actually arrives.
#[test]
fn a_screen_with_no_marks_allocates_nothing_for_them() {
    let mut s = screen();
    s.put(0, 0, 'a', FG, 0, 0, 100);
    s.scroll_up(0, 2, 1, Blank::NONE);
    assert_eq!(s.mark_storage_bytes(), 0);

    s.put(0, 0, 'e', FG, 0, 0, 100);
    s.add_combining(0, 0, '\u{0301}');
    assert!(s.mark_storage_bytes() > 0);
}

/// Timing probe for the mark cap, not a gate: reading a viewport is the axis the plan
/// measures at 2.2 ns/cell, and `SourceCell` carries `Marks` inline, so widening the
/// array is the one way this change could cost frame time. Best of N, never the mean —
/// the mean measures the machine's other load.
#[test]
#[ignore = "timing; run with --release --ignored --nocapture"]
fn probe_viewport_read_cost() {
    let (cols, rows) = (200u16, 50u16);
    let mut s = Screen::new(cols, rows, FG);
    for row in 0..rows {
        for col in 0..cols {
            s.put(col, row, 'a', FG, 0, 0, 100);
        }
    }
    let cells = usize::from(cols) * usize::from(rows);
    let mut best = f64::MAX;
    for _ in 0..40 {
        let start = std::time::Instant::now();
        let mut sink = 0u32;
        for row in 0..rows {
            for col in 0..cols {
                if let Some(cell) = s.cell(col, row) {
                    sink = sink.wrapping_add(cell.ch as u32).wrapping_add(cell.fg);
                }
            }
        }
        let ns = start.elapsed().as_nanos() as f64 / cells as f64;
        std::hint::black_box(sink);
        best = best.min(ns);
    }
    eprintln!(
        "чтение вьюпорта {cols}×{rows}: {best:.2} нс/ячейку, MAX_MARKS = {}, \
         SourceCell = {} Б",
        MAX_MARKS,
        size_of::<crate::SourceCell>()
    );
}

/// What the mark cap costs, in bytes, pinned so a future change to `MAX_MARKS` shows
/// up as a number rather than as a slow drift.
///
/// The array is allocated lazily and whole: a grid with no combining mark anywhere
/// holds zero, and the first mark anywhere costs the entire grid. That is the shape of
/// the trade — the common session pays nothing, a session with any marked text pays
/// `cols * rows * size_of::<Marks>()`. At the 200×50 the plan measures against, three
/// marks is 120 KB where two was 80 KB.
#[test]
fn the_mark_cap_costs_this_many_bytes() {
    assert_eq!(size_of::<Marks>(), MAX_MARKS * size_of::<char>());
    // The per-frame side of the same cost: `SourceCell` is built for every visible
    // cell each frame, and it carries `Marks` inline. Measured, not derived — `[char; 3]`
    // is 12 bytes but where the struct lands depends on field order and padding.
    // 40 since G6's underline colour (`R7-02c`), 36 since B5 (`R7-02g`), 32 before it,
    // 28 at `MAX_MARKS = 2`. Each rise is four bytes and each is the same kind of thing:
    // B5's `ClusterId` plus its padding, then G6's `u32` colour filling that padding's
    // successor. **This is the one place in either change where a number went up** —
    // stated rather than absorbed, which is what this assertion exists for. It is not a
    // per-cell storage cost: `SourceCell` is a by-value temporary the glyph pass builds
    // and drops per cell, never an array, so this is stack traffic and not scrollback.
    // The stored cost is independent — marks remain in their lazy side table rather than
    // inflating every packed `Cell`.
    assert_eq!(
        size_of::<crate::SourceCell>(),
        40,
        "was 36 before G6's underline colour, 32 before B5, 28 at MAX_MARKS = 2"
    );

    let mut s = screen();
    assert_eq!(s.mark_storage_bytes(), 0, "no marks, no array");
    s.put(0, 0, 'e', FG, 0, 0, 100);
    s.add_combining(0, 0, '\u{0301}');
    assert_eq!(
        s.mark_storage_bytes(),
        10 * 3 * size_of::<Marks>(),
        "one mark allocates the whole grid, and this is what that grid costs"
    );
}

#[test]
fn a_mark_with_no_base_character_is_ignored() {
    let mut s = screen();
    s.add_combining(0, 0, '\u{0301}');
    assert_eq!(s.cell(0, 0), None);
    assert_eq!(s.mark_storage_bytes(), 0);
}
