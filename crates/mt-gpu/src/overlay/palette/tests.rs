use super::*;

/// Types a query the way the user does, so the ranking runs through `key`.
fn type_query(palette: &mut Palette, query: &str) {
    for c in query.chars() {
        palette.key(Key::Char(c), Mods::default(), 0.0);
    }
}

fn cells(title: &str, query: &str) -> Option<(i32, Vec<u16>)> {
    let mut out = Vec::new();
    score(title, query, &mut out).map(|s| (s, out))
}

/// Arrowing down through a list longer than the panel has to bring the list with it.
///
/// `draw_list` drops any line that would straddle the panel's bottom edge, so a
/// selection that walks past it stops being drawn at all — no band, no row — while
/// `⏎` goes on running whatever is selected. Only the upward half of the follow
/// existed.
///
/// Driven by a query rather than by the empty list. Until 2026-08-19 the group
/// listing alone overflowed the panel, because the catalogue's own group was a fifth
/// one; four groups of three fit it with 11 pt to spare.
///
/// `use` matches rows across **three** groups — the themes, the block-navigation commands
/// whose titles carry u·s·e as a subsequence, and `toggle cursor easing`. Three is not
/// *more* than `BROAD_GROUP_COUNT`, so §4's three-per-group cap does not apply and the
/// full set is listed. That is a boundary: a fourth matching scope would re-apply the
/// cap and collapse this to 12 rows — which is what the guard below is for, so the
/// test says so rather than quietly passing on a short list.
#[test]
fn the_list_follows_the_selection_downwards() {
    let mut palette = Palette::in_memory();
    type_query(&mut palette, "use");
    let window = (PANEL_MAX_H_PT - QUERY_H_PT - LIST_PAD_TOP_PT - LIST_PAD_BOTTOM_PT).max(ROW_H_PT);
    assert!(
        palette.content_pt() > PANEL_MAX_H_PT,
        "the list no longer overflows the panel; this test has nothing to check"
    );

    for _ in 0..palette.lines.len() {
        let target = palette.step(1);
        palette.select(target, false, 0.0);
        let top = palette.line_offset_pt(palette.scroll);
        let bottom = palette.line_offset_pt(palette.selected) + ROW_H_PT;
        assert!(
            palette.selected >= palette.scroll && bottom - top <= window + 0.001,
            "line {} sits outside the window: {top} … {bottom} against {window}",
            palette.selected
        );
    }
}

/// §5 says a scope hit carries **no** highlight. A failed title match still leaves the
/// run it got through in the cell buffer, so it has to be dropped before the scope
/// fallback is considered — otherwise the row lights up a partial prefix of a title
/// the query never matched.
#[test]
fn a_scope_fallback_carries_no_highlight() {
    let mut palette = Palette::in_memory();
    // `THEME` contains t, h, m in order; `use graphite` gets as far as its `t` and
    // then has no `m` — so the row falls through to the scope with a partial run of
    // matched cells already pushed.
    type_query(&mut palette, "thm");
    let mut fallbacks = 0;
    for ranked in &palette.ranked {
        let command = &palette.commands[ranked.command];
        if score(&command.title, &palette.query, &mut Vec::new()).is_some() {
            continue;
        }
        fallbacks += 1;
        assert_eq!(
            ranked.cells.1, 0,
            "`{}` matched only by scope but kept {} highlighted cells",
            command.title, ranked.cells.1
        );
    }
    assert!(
        fallbacks > 0,
        "no row took the scope fallback, so this test checked nothing"
    );
}

/// A destructive row wants a second press, and a click has to be able to be that
/// second press. `click` passed `f64::MAX` as the clock; `run` arms the window at
/// `now + CONFIRM_SECONDS`, which is still `f64::MAX`, so `now < until` was
/// `MAX < MAX` — false — and the row re-armed on every click for ever.
#[test]
fn two_clicks_run_a_destructive_row() {
    let mut palette = Palette::in_memory();
    let index = palette
        .commands
        .iter()
        .position(|c| c.destructive)
        .expect("the catalogue has a destructive command");
    let title = palette.commands[index].title.clone();
    type_query(&mut palette, &title);
    // The exact title puts it on row 0, where §6.3 lets it sit.
    assert_eq!(
        palette.selected_index(),
        Some(index),
        "the exact title did not select the destructive row"
    );

    // Through `click`, not `run`: the bug was the clock `click` handed over, and a
    // test that called `run` directly would have passed all along.
    let scale = 2.0;
    let panel = panel_rect([1600.0, 1000.0], scale, palette.content_pt());
    let row_y = panel.y
        + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale
        + (palette.line_offset_pt(palette.selected) + ROW_H_PT / 2.0) * scale;
    let point = [panel.x + panel.w / 2.0, row_y];

    assert_eq!(
        palette.click(point, panel, scale, 1.0),
        None,
        "the first click ran a destructive command outright"
    );
    assert!(
        palette
            .click(point, panel, scale, 1.0 + CONFIRM_SECONDS / 2.0)
            .is_some(),
        "the second click inside the confirm window did not run it"
    );
}

/// §5: "A prefix match always outranks a scattered subsequence."
#[test]
fn a_prefix_outranks_a_scatter() {
    let prefix = cells("format all buffers", "for").expect("prefix").0;
    let scatter = cells("focus previous block", "for").expect("scatter").0;
    assert!(
        prefix > scatter,
        "prefix {prefix} did not beat scatter {scatter}"
    );
}

/// A match after a separator is a word start and scores like one.
#[test]
fn a_word_start_beats_a_mid_word_hit() {
    let start = cells("a nice thing", "n").expect("word start").0;
    let middle = cells("inert", "n").expect("mid word").0;
    assert!(start > middle, "{start} did not beat {middle}");
}

#[test]
fn a_query_that_is_not_a_subsequence_does_not_match() {
    assert!(cells("format all buffers", "zz").is_none());
    // And it leaves no cells behind for the next candidate to inherit.
    let mut out = Vec::new();
    assert!(score("format all buffers", "zz", &mut out).is_none());
}

#[test]
fn matched_cells_come_back_ascending_and_in_the_right_places() {
    let (_, cells) = cells("format all buffers", "fab").expect("match");
    assert_eq!(cells, vec![0, 4, 11]);
}

/// §4: headers disappear at five results or fewer.
#[test]
fn headers_disappear_below_the_threshold() {
    let mut palette = Palette::in_memory();
    palette.query = String::from("use graph");
    palette.retype();
    assert!(
        palette.lines.iter().all(|l| matches!(l, Line::Row(_))),
        "a short list must be flat"
    );

    palette.query.clear();
    palette.retype();
    assert!(
        palette.lines.iter().any(|l| matches!(l, Line::Header(_))),
        "the full catalogue must be grouped"
    );
}

/// §4: group order is fixed and never re-ranked.
#[test]
fn group_order_is_the_spec_order() {
    let palette = Palette::in_memory();
    let headers: Vec<Scope> = palette
        .lines
        .iter()
        .filter_map(|line| match line {
            Line::Header(Group::Scope(scope)) => Some(*scope),
            Line::Header(Group::Recent) | Line::Row(_) => None,
        })
        .collect();
    let mut sorted = headers.clone();
    sorted.sort();
    assert_eq!(headers, sorted, "a group was re-ranked");
}

/// §4: at most three rows under any one header once the result set spans more than
/// three groups. Counted against the header above each row, not against the row's own
/// scope — a command in the `RECENT` block also appears in its group, and that second
/// appearance is not a fourth row of the group.
#[test]
fn a_broad_result_set_shows_three_rows_per_group() {
    let palette = Palette::in_memory();
    let mut header = None;
    let mut rows = 0usize;
    for line in &palette.lines {
        match line {
            Line::Header(group) => {
                header = Some(*group);
                rows = 0;
            }
            Line::Row(_) => {
                rows += 1;
                assert!(
                    rows <= MAX_ROWS_PER_GROUP,
                    "{:?} showed {rows} rows",
                    header.expect("a header above every row in a grouped list")
                );
            }
        }
    }
}

/// §6.3, and acceptance criterion 3: no destructive command on row 0 for a
/// non-exact-prefix query.
#[test]
fn a_destructive_command_never_holds_row_zero_by_accident() {
    let mut palette = Palette::in_memory();
    // A subsequence, not a prefix — which is exactly the case §6.3 guards.
    palette.query = String::from("clr");
    palette.retype();
    let first = palette.selected_command().expect("a row");
    assert!(
        !first.destructive,
        "`{}` took row 0 on a non-exact-prefix query",
        first.title
    );

    palette.query = String::from("clear the screen");
    palette.retype();
    assert!(
        palette.selected_command().expect("a row").destructive,
        "an exact prefix must be allowed to select it"
    );
}

/// §6.3: it takes two presses, and the first one runs nothing.
#[test]
fn a_destructive_command_wants_a_second_return() {
    let mut palette = Palette::in_memory();
    palette.query = String::from("clear the screen");
    palette.retype();
    assert_eq!(palette.run(0.0, true), None, "the first press must not run");
    assert!(palette.run(0.1, true).is_some(), "the second press runs it");
}

/// …and the offer expires rather than sitting armed forever.
#[test]
fn the_confirm_offer_expires() {
    let mut palette = Palette::in_memory();
    palette.query = String::from("clear the screen");
    palette.retype();
    assert_eq!(palette.run(0.0, true), None);
    assert_eq!(
        palette.run(CONFIRM_SECONDS + 0.1, true),
        None,
        "a press after the window must re-arm, not run"
    );
}

/// The hover is a **band of its own**, drawn under the selection and in a different
/// role: neutral where the selection is accent-tinted. If the two ever became the
/// same fill, the row the pointer is on and the row `⏎` would run would be
/// indistinguishable.
#[test]
fn a_hovered_row_draws_its_own_band_under_the_selection() {
    use crate::elements::kit::{DrawList, Metrics, UiFaces};
    use mt_atlas::{Atlas, FontSet};

    let scale = 2.0;
    let Ok(fonts) = FontSet::new(15.0, scale) else {
        eprintln!("no usable monospace font; skipping");
        return;
    };
    let mut atlas = Atlas::new(fonts);
    let mut faces = UiFaces::default();
    let theme = mt_core::default_theme();
    let m = Metrics::new(scale, 18.0, 48.0);

    let mut palette = Palette::in_memory();
    let panel = panel_rect([2400.0, 1400.0], scale, palette.content_pt());
    let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
    // Two rows below the selection, so the two bands cannot be the same rect.
    let row = palette
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| matches!(line, Line::Row(_)))
        .nth(2)
        .map(|(index, _)| index)
        .expect("a third row");
    palette.hover(
        Some([
            panel.x + 40.0,
            list_top + (palette.line_offset_pt(row) + ROW_H_PT / 2.0) * scale,
        ]),
        panel,
        scale,
    );
    assert_eq!(palette.hovered, Some(row));

    let mut list = DrawList::default();
    {
        let mut kit = Kit::new(&mut atlas, &mut faces, &mut list, &theme, m);
        palette.draw(&mut kit, panel, 1.0, 0.0, 0);
    }

    let hover_fill = theme.bg1();
    let band_fill = theme.selection_a();
    assert_ne!(hover_fill, band_fill, "the two bands became the same paint");

    let hover = list.shapes.iter().find(|s| s.fill == hover_fill);
    let band = list.shapes.iter().find(|s| s.fill == band_fill);
    let hover = hover.expect("no hover band was drawn");
    let band = band.expect("no selection band was drawn");
    assert_ne!(
        hover.origin[1], band.origin[1],
        "both bands landed on one row"
    );
}

/// The whole point of moving §7.2's ease into the vertex stage.
///
/// A band that reported itself as animating marked the panel stale on every frame of
/// the journey, and a stale panel is ~200 shapes and ~900 glyphs rebuilt and
/// re-uploaded — for each of the ~10 frames an ease takes, after every arrow press.
/// Now the CPU reports nothing and tells the pacer once how long to keep presenting.
#[test]
fn a_moving_band_neither_rebuilds_the_panel_nor_goes_unseen() {
    let mut palette = Palette::in_memory();
    let first = palette.first_row().expect("a row");
    palette.select(Some(first), true, 0.0);

    let target = palette.step(1);
    palette.select(target, false, 0.0);

    // Mid-flight: the journey is real…
    assert!(
        palette.ease.is_animating(0.01),
        "the band is not moving at all"
    );
    assert!(
        palette.wake_for(0.01) > 0.0,
        "the pacer was told nothing, so the slide would never be presented"
    );
    // …and the CPU has nothing to do about it on any frame of it.
    for frame in 0..12 {
        let now = f64::from(frame) / 60.0;
        assert!(
            !palette.advance(1.0 / 60.0, now),
            "frame {frame} reported the band as animating, which rebuilds the panel"
        );
    }
    // And it does finish, rather than easing forever below the settle threshold.
    assert!(!palette.ease.is_animating(1.0));
    assert_eq!(palette.wake_for(1.0), 0.0);
}

/// The pointer lights the row it is over, and only a row: a group header is not
/// something you can press.
#[test]
fn hovering_lights_a_row_and_never_a_header() {
    let mut palette = Palette::in_memory();
    let scale = 2.0;
    let panel = panel_rect([2400.0, 1400.0], scale, palette.content_pt());
    let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;

    // The first line of the full catalogue is a header, the second is a row.
    assert!(matches!(palette.lines[0], Line::Header(_)));
    let on_header = [panel.x + 40.0, list_top + HEADER_H_PT * scale / 2.0];
    assert!(!palette.hover(Some(on_header), panel, scale));
    assert_eq!(palette.hovered, None, "a header lit up");

    let on_row = [
        panel.x + 40.0,
        list_top + (HEADER_H_PT + ROW_H_PT / 2.0) * scale,
    ];
    assert!(palette.hover(Some(on_row), panel, scale));
    assert_eq!(palette.hovered, Some(1));
}

/// The row the pointer lights has to be the row that is **drawn** there, at every
/// scroll position.
///
/// Drawing and hit-testing each used to walk the list themselves. They agreed exactly
/// until the list scrolled — one started at the first line, the other skipped to the
/// first visible one, both from the same `y` — and the highlight then sat a whole
/// scroll-distance from the cursor. This walks every scroll offset and asks both
/// sides the same question.
#[test]
fn the_hovered_row_is_the_row_drawn_under_the_pointer_at_any_scroll() {
    let mut palette = Palette::in_memory();
    let scale = 2.0;
    let panel = panel_rect([2400.0, 1400.0], scale, palette.content_pt());
    let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
    let list_bottom = panel.bottom() - LIST_PAD_BOTTOM_PT * scale;

    for offset in 0..6 {
        palette.scroll = offset;
        for index in 0..palette.lines.len() {
            let Some(box_) = palette.line_box(index, list_top, list_bottom, scale) else {
                continue;
            };
            // The middle of the box the renderer would draw this line into.
            let point = [panel.x + 40.0, box_.y + box_.h / 2.0];
            assert_eq!(
                palette.line_at(point, panel, scale),
                Some(index),
                "at scroll {offset}, the centre of line {index}'s drawn box hit \
                 something else"
            );
        }
    }
}

/// A wheel notch moves the list under a pointer that has not moved, so the highlight
/// has to follow the content rather than stay on a line index.
#[test]
fn scrolling_re_resolves_the_hover_under_a_still_pointer() {
    let mut palette = Palette::in_memory();
    let scale = 2.0;
    let panel = panel_rect([2400.0, 1400.0], scale, palette.content_pt());
    let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
    let list_bottom = panel.bottom() - LIST_PAD_BOTTOM_PT * scale;

    // Park the pointer on whatever occupies the fourth visible line.
    let index = (0..palette.lines.len())
        .filter(|i| palette.line_box(*i, list_top, list_bottom, scale).is_some())
        .nth(3)
        .expect("a fourth visible line");
    let box_ = palette
        .line_box(index, list_top, list_bottom, scale)
        .unwrap();
    let point = [panel.x + 40.0, box_.y + box_.h / 2.0];
    palette.hover(Some(point), panel, scale);
    let before = palette.hovered;
    assert!(before.is_some());

    palette.scroll(-2.0, panel, scale);
    assert_ne!(
        palette.hovered, before,
        "the hover stayed on the old line index"
    );
    assert_eq!(
        palette.hovered,
        palette.line_at(point, panel, scale),
        "the hover and the pointer disagree after a scroll"
    );
}

/// A pointer sliding *within* one row must not report a change — every event that
/// says nothing new would otherwise rebuild the panel's geometry and wake a frame.
#[test]
fn hovering_the_same_row_twice_changes_nothing() {
    let mut palette = Palette::in_memory();
    let scale = 2.0;
    let panel = panel_rect([2400.0, 1400.0], scale, palette.content_pt());
    let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
    let y = list_top + (HEADER_H_PT + ROW_H_PT / 2.0) * scale;

    assert!(palette.hover(Some([panel.x + 40.0, y]), panel, scale));
    assert!(!palette.hover(Some([panel.x + 200.0, y]), panel, scale));
    assert!(
        palette.hover(None, panel, scale),
        "leaving the panel is a change"
    );
    assert_eq!(palette.hovered, None);
}

/// The list under the pointer is a different list after a keystroke, so a highlight
/// left on line 4 would be pointing at whatever moved into that slot.
#[test]
fn typing_drops_the_hover() {
    let mut palette = Palette::in_memory();
    let scale = 2.0;
    let panel = panel_rect([2400.0, 1400.0], scale, palette.content_pt());
    let list_top = panel.y + (QUERY_H_PT + LIST_PAD_TOP_PT) * scale;
    palette.hover(
        Some([
            panel.x + 40.0,
            list_top + (HEADER_H_PT + ROW_H_PT / 2.0) * scale,
        ]),
        panel,
        scale,
    );
    assert!(palette.hovered.is_some());
    palette.key(Key::Char('u'), Mods::default(), 0.0);
    assert_eq!(palette.hovered, None);
}

/// §6.1: typing resets the selection to row 0.
#[test]
fn typing_resets_the_selection() {
    let mut palette = Palette::in_memory();
    let second = palette.step(1);
    palette.select(second, false, 0.0);
    assert_ne!(palette.selected, palette.first_row().unwrap());
    palette.key(Key::Char('u'), Mods::default(), 0.0);
    assert_eq!(palette.selected, palette.first_row().unwrap());
}

/// §6.1: the selection wraps at both ends.
#[test]
fn the_selection_wraps() {
    let mut palette = Palette::in_memory();
    let first = palette.first_row().expect("a row");
    palette.select(Some(first), true, 0.0);
    let previous = palette.step(-1).expect("wrap");
    assert!(previous > first, "moving up from the first row must wrap");
}

/// §6.2: `⇥` completes the query and does not run.
#[test]
fn tab_completes_without_running() {
    let mut palette = Palette::in_memory();
    palette.query = String::from("use emb");
    palette.retype();
    let (outcome, action) = palette.key(Key::Tab, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    assert!(action.is_none(), "tab ran the command");
    assert_eq!(palette.query, "use ember");
}

/// §6.2: backspace on an empty query closes.
#[test]
fn backspace_on_an_empty_query_closes() {
    let mut palette = Palette::in_memory();
    let (outcome, action) = palette.key(Key::Backspace, Mods::default(), 0.0);
    assert_eq!(outcome, KeyOutcome::Consumed);
    assert_eq!(action, Some(Action::ClosePalette));
}

/// §6.4: no match is one dim row, and the counter still reads.
#[test]
fn no_match_is_a_state_not_an_empty_panel() {
    let mut palette = Palette::in_memory();
    palette.query = String::from("zzzzzz");
    palette.retype();
    assert!(palette.lines.is_empty());
    assert!(palette.counter.starts_with("0 of "));
}

/// §8: every command has a stable dotted id, an imperative lower-case title and a
/// scope. The generated theme and element rows are checked for the title rule only —
/// their ids are the theme key and a shared `element` tag.
#[test]
fn every_command_obeys_the_naming_rules() {
    for command in catalogue() {
        assert_eq!(
            command.title,
            command.title.to_lowercase(),
            "`{}` is not lower case",
            command.title
        );
        let words = command.title.split_whitespace().count();
        assert!(
            (2..=4).contains(&words),
            "`{}` is {words} words, not 2–4",
            command.title
        );
        assert!(
            !command
                .title
                .to_uppercase()
                .starts_with(command.scope.label()),
            "`{}` repeats its scope",
            command.title
        );
    }
}

/// §5's incremental narrowing must produce the same set as a cold rank.
#[test]
fn narrowing_agrees_with_ranking_from_scratch() {
    let mut incremental = Palette::in_memory();
    for c in "fin".chars() {
        incremental.query.push(c);
        incremental.rank();
    }
    let mut cold = Palette::in_memory();
    cold.query = String::from("fin");
    cold.ranked_for = String::from("\u{0}");
    cold.rank();

    let left: Vec<usize> = incremental.ranked.iter().map(|r| r.command).collect();
    let right: Vec<usize> = cold.ranked.iter().map(|r| r.command).collect();
    assert_eq!(left, right);
}

/// Recency breaks ties; it never overrides a materially better match (§5).
#[test]
fn recency_cannot_beat_a_better_match() {
    let mut palette = Palette::in_memory();
    let prefix = palette
        .commands
        .iter()
        .position(|c| c.id == "session.find")
        .expect("a command");
    palette.commands[prefix].title = String::from("format all buffers");
    let scattered = palette
        .commands
        .iter()
        .position(|c| c.title == "focus previous block")
        .expect("a command");
    palette.recency[scattered] = 100.0;
    palette.query = String::from("for");
    palette.ranked_for = String::from("\u{0}");
    palette.rank();
    assert_eq!(
        palette.selected_command().map(|c| c.title.as_str()),
        Some("format all buffers"),
        "a saturated recency score outranked a prefix match"
    );
}

/// The block needs a header that is not a scope: `rank` matches the query against
/// scope names as a fallback (§5), so a `Recent` *scope* would be typeable and every
/// command would answer to two scopes.
#[test]
fn a_recent_header_is_not_a_scope() {
    assert_eq!(Group::Recent.label(), "RECENT");
    assert_eq!(Group::Scope(Scope::Session).label(), Scope::Session.label());
    assert!(
        !Scope::ORDER.iter().any(|scope| scope.label() == "RECENT"),
        "`Recent` must stay out of `Scope`"
    );
}

/// The block Alex asked for. A departure from §6.4 ("empty query | full catalogue,
/// grouped"), recorded in the design doc — the user's instruction wins.
///
/// `settings.fx.blocks` is the deepest thing in the last group, so a stamp alone
/// lifting it to row 0 can only be the block doing it.
#[test]
fn the_last_command_run_leads_the_list() {
    let mut palette = Palette::in_memory();
    let index = palette
        .commands
        .iter()
        .position(|c| c.id == "settings.fx.blocks")
        .expect("a command");
    palette.used_at[index] = 1_786_500_000.0;
    palette.opened();

    assert_eq!(palette.lines[0], Line::Header(Group::Recent));
    assert_eq!(
        palette.selected_command().map(|c| c.id),
        Some("settings.fx.blocks"),
        "the most recently run command did not lead the list"
    );
}

/// Newest first, and never deeper than a group.
#[test]
fn the_recent_block_is_newest_first_and_capped() {
    let mut palette = Palette::in_memory();
    let ids = [
        "settings.fx.blocks",
        "blocks.previous",
        "session.find",
        "session.paste",
    ];
    for (offset, id) in ids.iter().enumerate() {
        let index = palette
            .commands
            .iter()
            .position(|c| c.id == *id)
            .expect("a command");
        palette.used_at[index] = 1_786_500_000.0 + offset as f64;
    }
    palette.opened();

    let recent: Vec<&str> = palette.lines[1..=MAX_ROWS_PER_GROUP]
        .iter()
        .map(|line| match line {
            Line::Row(position) => palette.commands[palette.ranked[*position].command].id,
            Line::Header(_) => panic!("a header inside the block"),
        })
        .collect();
    assert_eq!(
        recent,
        ["session.paste", "session.find", "blocks.previous"],
        "the block is not newest-first"
    );
    assert_eq!(
        palette.lines[MAX_ROWS_PER_GROUP + 1],
        Line::Header(Group::Scope(Scope::Session)),
        "the block must be exactly three rows deep"
    );
}

/// §5: recency never overrides a materially better match, so the block is an
/// empty-query affordance and nothing else.
#[test]
fn a_typed_query_has_no_recent_block() {
    let mut palette = Palette::in_memory();
    let index = palette
        .commands
        .iter()
        .position(|c| c.id == "settings.fx.blocks")
        .expect("a command");
    palette.used_at[index] = 1_786_500_000.0;
    palette.opened();
    type_query(&mut palette, "e");

    // Without this the test would also pass from the flat branch — five results or
    // fewer never reach `push_recent` at all, and the gate would go untested.
    assert!(
        palette.lines.iter().any(|l| matches!(l, Line::Header(_))),
        "the fixture has to be a grouped list"
    );
    assert!(
        !palette.lines.contains(&Line::Header(Group::Recent)),
        "a query must be ranked on match quality alone"
    );
}

/// A fresh install has no history, so it has today's list exactly.
#[test]
fn a_palette_with_no_history_has_no_block() {
    let palette = Palette::in_memory();
    assert!(!palette.lines.contains(&Line::Header(Group::Recent)));
    assert_eq!(palette.lines[0], Line::Header(Group::Scope(Scope::Session)));
}

/// The block is laid over the catalogue, not carved out of it — which is what keeps
/// §6.4's "full catalogue, grouped" literally true below it.
///
/// The counter is set as well as the stamp: without it `toggle command gutter` is the
/// longest title in `SETTINGS` and would lose the group's three rows on the tie-break,
/// which would test the wrong thing.
#[test]
fn a_recent_command_still_appears_in_its_group() {
    let mut palette = Palette::in_memory();
    let index = palette
        .commands
        .iter()
        .position(|c| c.id == "settings.fx.blocks")
        .expect("a command");
    palette.used_at[index] = 1_786_500_000.0;
    palette.recency[index] = 100.0;
    palette.opened();

    let mut group = None;
    let mut seen = Vec::new();
    for line in &palette.lines {
        match line {
            Line::Header(header) => group = Some(*header),
            Line::Row(position) => {
                if palette.ranked[*position].command == index {
                    seen.push(group.expect("a header above every row"));
                }
            }
        }
    }
    assert_eq!(
        seen,
        [Group::Recent, Group::Scope(Scope::Settings)],
        "a recent command must appear twice: in the block and in its group"
    );
}

/// §1's third rule — the first row is safe to press blind — and §6.3. A block whose
/// whole purpose is `⏎` without looking is the last place a destructive command
/// belongs.
#[test]
fn a_destructive_command_never_enters_the_block() {
    let mut palette = Palette::in_memory();
    let clear = palette
        .commands
        .iter()
        .position(|c| c.id == "session.clear")
        .expect("a command");
    assert!(
        palette.commands[clear].destructive,
        "the fixture must be destructive"
    );
    palette.used_at[clear] = 1_786_500_000.0;
    palette.opened();
    assert!(
        !palette.lines.contains(&Line::Header(Group::Recent)),
        "the only recent command was destructive, so there is no block at all"
    );

    // …and it is filtered, not merely suppressed: an older safe command still fills
    // the block, and the newer destructive one does not push in above it.
    let find = palette
        .commands
        .iter()
        .position(|c| c.id == "session.find")
        .expect("a command");
    palette.used_at[find] = 1_786_499_000.0;
    palette.opened();
    assert_eq!(palette.lines[0], Line::Header(Group::Recent));
    assert_eq!(
        palette.selected_command().map(|c| c.id),
        Some("session.find"),
        "the block took the destructive command anyway"
    );
}

/// Both counters survive a write and a read.
///
/// This used to run on an element row, because those filed their history under a
/// *title* — 2–4 words (§8) — and the loader's `split_once(' ')` dropped every one of
/// them. No command writes a multi-word key any more; the read half of that hazard is
/// still live and is covered by the test below.
#[test]
fn both_counters_survive_a_round_trip() {
    let commands = catalogue();
    let theme = commands
        .iter()
        .position(|c| c.title.starts_with("use "))
        .expect("a theme command");
    let mut recency = vec![0.0; commands.len()];
    let mut used_at = vec![0.0; commands.len()];
    recency[theme] = 0.93;
    used_at[theme] = 1_786_500_000.5;

    let text = format_recency(&commands, &recency, &used_at);
    let (read_recency, read_used_at) = parse_recency(&text, &commands);
    assert!(
        (read_recency[theme] - 0.93).abs() < 0.001,
        "the counter was dropped: {text:?}"
    );
    assert!(
        (read_used_at[theme] - 1_786_500_000.5).abs() < 0.001,
        "the timestamp was dropped: {text:?}"
    );
}

/// A file written before `used_at` existed still loads — including a line keyed by a
/// **title with a space in it**, which is what the old element rows wrote and what the
/// `rsplit_once(' ')` reader has to keep handling. A theme's title is the multi-word
/// key that outlived them.
#[test]
fn a_two_field_file_from_an_older_build_still_loads() {
    let commands = catalogue();
    let dotted = commands
        .iter()
        .position(|c| c.id == "session.find")
        .expect("session.find");
    let spaced = commands
        .iter()
        .position(|c| c.title.starts_with("use "))
        .expect("a multi-word title");
    let text = format!("session.find 0.500\n{} 0.250\n", commands[spaced].title);

    let (recency, used_at) = parse_recency(&text, &commands);
    assert!(
        (recency[dotted] - 0.5).abs() < 0.001,
        "a dotted id was dropped"
    );
    assert!(
        (recency[spaced] - 0.25).abs() < 0.001,
        "a line keyed by a spaced title has to be recovered, not dropped"
    );
    assert_eq!(used_at[dotted], 0.0, "an old line means `never run`");
}

/// Running a command stamps the clock, which is what the `RECENT` block reads.
#[test]
fn running_a_command_stamps_the_clock() {
    let mut palette = Palette::in_memory();
    palette.query = String::from("clear the selection");
    palette.retype();
    let index = palette.selected_index().expect("a row");
    assert_eq!(palette.used_at[index], 0.0, "nothing has run yet");

    palette
        .run(0.0, true)
        .expect("a non-destructive command runs");
    assert!(palette.used_at[index] > 0.0, "`note_use` left no timestamp");
}
