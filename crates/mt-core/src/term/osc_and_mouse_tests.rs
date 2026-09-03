use super::*;

/// The rows an element reserves are **real grid rows**: they carry the object's tag,
/// they scroll with the output around them, and the cursor ends below them so the
/// next thing written does not land inside the element.
///
/// Exercised through `Term` directly — `Session::place_element` is the same three
/// calls with a pty attached.
#[test]
fn placing_an_element_reserves_whole_rows_and_leaves_the_cursor_below() {
    let mut term = Term::new(30, 10);
    feed(&mut term, "$ ui table");

    let before = term.cursor_line();
    term.advance(b"\r\n", 0);
    let anchor = term.cursor_line();
    for _ in 0..3 {
        term.advance(b"\r\n", 0);
    }
    term.place_object(anchor, InlineObject { kind: 11, rows: 3 });

    assert!(anchor > before, "the element did not start on a fresh line");
    assert_eq!(
        term.cursor_line(),
        anchor + 3,
        "the cursor is not below the element"
    );

    // Exactly the reserved lines carry the tag.
    assert!(term.objects().at(anchor).is_some());
    assert!(term.objects().at(anchor + 2).is_some());
    assert!(
        term.objects().at(anchor + 3).is_none(),
        "the tag ran past the rows the element reserved"
    );
    assert!(
        term.objects().at(before).is_none(),
        "the prompt line was claimed"
    );
}

/// §5: an inline object lives at an absolute line, so it must die when that line
/// falls out of history — and **not before**. `ObjectTable::trim_before` has existed
/// since P1.4 with nothing calling it; this is the caller.
#[test]
fn an_object_is_dropped_once_its_last_row_leaves_history() {
    let mut term = Term::new(20, 3);
    term.set_history_limit(4);

    let anchor = term.cursor_line();
    term.place_object(anchor, InlineObject { kind: 1, rows: 2 });
    assert_eq!(term.objects().len(), 1);

    // Reach is 3 visible rows plus 4 of history — seven lines. The object sits on
    // lines 0..=1, so the viewport has to pass line 8 before its *last* row falls
    // out; thirty is comfortably past.
    for _ in 0..30 {
        feed(&mut term, "x\r\n");
    }
    assert_eq!(
        term.objects().len(),
        0,
        "the object outlived the lines it was anchored to"
    );
}

/// The other half of the rule: an object still partly reachable must survive, or a
/// half-scrolled element would vanish while still on screen.
#[test]
fn an_object_still_within_reach_survives_trimming() {
    let mut term = Term::new(20, 3);
    term.set_history_limit(8);

    let anchor = term.cursor_line();
    term.place_object(anchor, InlineObject { kind: 1, rows: 4 });
    for _ in 0..3 {
        feed(&mut term, "x\r\n");
    }
    assert_eq!(term.objects().len(), 1, "an object in reach was trimmed");
}

/// The hot path: trimming must cost nothing when there is nothing to trim, which is
/// every session that never places an object.
#[test]
fn trimming_an_empty_table_touches_nothing() {
    let mut term = Term::new(20, 3);
    term.set_history_limit(4);
    for _ in 0..200 {
        feed(&mut term, "x\r\n");
    }
    assert!(term.objects().is_empty());
}

fn feed(t: &mut Term, text: &str) {
    t.advance(text.as_bytes(), 1000);
}

fn term(cols: u16, rows: u16) -> Term {
    Term::new(cols, rows)
}

#[test]
fn mouse_mode_bits_are_independent_while_the_event_selector_is_exclusive() {
    let mut t = Term::new(20, 5);
    assert!(!t.state.mouse.active());

    feed(&mut t, "\x1b[?1000h\x1b[?1006h");
    assert_eq!(t.state.mouse.mode(1000), Some(true));
    assert_eq!(t.state.mouse.mode(1006), Some(true));
    assert_eq!(t.state.mouse.mode(1002), Some(false));

    feed(&mut t, "\x1b[?1002h");
    assert_eq!(t.state.mouse.mode(1002), Some(true));

    feed(&mut t, "\x1b[?1002l");
    assert_eq!(t.state.mouse.mode(1002), Some(false));
    assert_eq!(
        t.state.mouse.mode(1000),
        Some(true),
        "1002l must not clear 1000's reported bit"
    );
    assert_eq!(t.state.mouse.mode(1006), Some(true));
    assert!(!t.state.mouse.active(), "1002l selects no event reporting");
}

#[test]
fn mouse_selector_follows_stream_order_duplicates_and_inactive_resets() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "\x1b[?9;1000;1002;1003h");
    for mode in [9, 1000, 1002, 1003] {
        assert_eq!(t.state.mouse.mode(mode), Some(true), "reported bit {mode}");
    }
    assert!(t.state.mouse.wants(MouseEvent::Motion), "1003 was last");

    feed(&mut t, "\x1b[?1000l\x1b[?1000l");
    assert_eq!(t.state.mouse.mode(1000), Some(false));
    assert_eq!(t.state.mouse.mode(1003), Some(true));
    assert!(
        !t.state.mouse.active(),
        "resetting inactive 1000 selects no reporting without clearing 1003's bit"
    );

    feed(&mut t, "\x1b[?1002h\x1b[?1002h");
    assert!(t.state.mouse.wants(MouseEvent::Drag));
    assert!(!t.state.mouse.wants(MouseEvent::Motion));
}

#[test]
fn unsupported_mouse_modes_remain_truthful_and_unaliased() {
    let mut t = Term::new(20, 5);
    feed(
        &mut t,
        "\x1b[?1001;1005;1015h\x1b[?1001$p\x1b[?1005$p\x1b[?1015$p",
    );
    assert!(!t.state.mouse.active());
    assert_eq!(t.state.mouse.mode(1005), None);
    assert_eq!(t.state.reply, b"\x1b[?1001;0$y\x1b[?1005;0$y\x1b[?1015;0$y");
}

#[test]
fn alternate_screen_preserves_mouse_bits_and_active_selectors() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "\x1b[?1002;1006h\x1b[?1049h\x1b[?1049l");
    assert_eq!(t.state.mouse.mode(1002), Some(true));
    assert_eq!(t.state.mouse.mode(1006), Some(true));
    assert!(t.state.mouse.wants(MouseEvent::Drag));
    assert!(!t.state.mouse.wants(MouseEvent::Motion));
}

/// The modes arrive in one sequence in practice, and a private-mode list must not
/// stop at the first parameter it does not recognize.
#[test]
fn a_combined_mode_sequence_sets_every_mode_in_it() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "\x1b[?1000;1002;1006h");
    assert_eq!(t.state.mouse.mode(1000), Some(true));
    assert_eq!(t.state.mouse.mode(1002), Some(true));
    assert_eq!(t.state.mouse.mode(1006), Some(true));
    assert!(t.state.mouse.wants(MouseEvent::Drag));
}

/// We advertise `TERM=xterm-256color`, which promises an answer. A terminal that
/// stays silent makes `readline` mis-wrap prompts and makes some TUIs wait out a
/// timeout on startup — so the reply existing at all is the property under test.
#[test]
fn primary_da_answers_as_a_vt220_with_ansi_colour() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[c");
    assert_eq!(t.state.reply, b"\x1b[?62;22c");
}

/// Sixel is parameter 4 and we have not implemented it. Claiming it would make
/// programs send image data we drop, which is worse than not claiming it.
#[test]
fn primary_da_claims_nothing_we_cannot_do() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[c");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    let params: Vec<&str> = reply
        .trim_start_matches("\x1b[?")
        .trim_end_matches('c')
        .split(';')
        .collect();
    assert!(
        !params.contains(&"4"),
        "sixel claimed but not implemented: {reply}"
    );
}

/// Three combining marks on one base survive, because real text has them.
///
/// The cap was two, on the reasoning that a base plus two marks covers what occurs.
/// Counted over real text it very nearly does — Vietnamese in NFD, Thai, Arabic with
/// shadda plus fatha, and Hebrew with ordinary niqqud all peak at two. **Biblical
/// Hebrew with cantillation does not:** Genesis 1:1 needs three on two of its eighteen
/// bases, and the third was dropped silently, which is text corruption the user sees.
///
/// The word tested is `שִׁ֖` from that verse: shin, then its right dot, then hiriq,
/// then the tipeha accent — one base carrying three marks, in the order the file has
/// them.
#[test]
fn three_combining_marks_survive_on_one_base() {
    let mut t = Term::new(20, 4);
    feed(&mut t, "\u{05E9}\u{05C1}\u{05B4}\u{0596}");
    let cell = t.cell(0, 0).expect("the base landed on the first cell");
    assert_eq!(cell.ch, '\u{05E9}', "the base is the shin itself");
    let kept: Vec<char> = cell.marks.iter().copied().filter(|c| *c != '\0').collect();
    assert_eq!(
        kept,
        vec!['\u{05C1}', '\u{05B4}', '\u{0596}'],
        "a cantillated Hebrew base lost a mark"
    );
}

/// A third mark has to survive a **rewrap**, which carries marks by a different path
/// than the cell writer: `reflow.rs` moves them as `Option<&[Marks]>` into
/// `Option<Vec<Marks>>`. Those are `MAX_MARKS`-wide and so they compile whatever the
/// cap is — compiling is not surviving, and the tests around them were written when the
/// cap was two.
#[test]
fn a_third_mark_survives_a_rewrap() {
    let mut t = Term::new(20, 4);
    feed(&mut t, "\u{05E9}\u{05C1}\u{05B4}\u{0596}");
    t.resize(10, 4);
    let cell = t.cell(0, 0).expect("the base is still on the first cell");
    let kept: Vec<char> = cell.marks.iter().copied().filter(|c| *c != '\0').collect();
    assert_eq!(
        kept,
        vec!['\u{05C1}', '\u{05B4}', '\u{0596}'],
        "a rewrap dropped the third mark"
    );
}

/// And it has to survive the trip into **history**, which is a third path again:
/// `HistoryLine.marks` is an `Option<Box<[Marks]>>` built when the line scrolls off.
/// The oracle cannot see a loss here — A3 reads history through `write_chars`, which is
/// one char per column and carries no marks at all — so this is the only witness.
#[test]
fn a_third_mark_survives_the_trip_into_history() {
    let mut t = Term::new(20, 4);
    feed(&mut t, "\u{05E9}\u{05C1}\u{05B4}\u{0596}\r\n");
    for _ in 0..6 {
        feed(&mut t, "x\r\n");
    }
    let oldest = t.line_range().start;
    let line = t
        .absolute_line(oldest)
        .expect("the scrolled-off line is still readable");
    let mut text = String::new();
    line.write_text(0, 20, &mut text);
    assert_eq!(
        text, "\u{05E9}\u{05C1}\u{05B4}\u{0596}",
        "history dropped a mark the live grid had kept"
    );
}

/// **A ⌘C of a family emoji copies the whole sequence, not its first person.**
///
/// This is the regression B5's storage would otherwise have introduced, and it is a
/// data loss rather than a cosmetic one. Before the cluster existed, 👨‍👩‍👧‍👦 was four
/// pictographs in four cells with the joiners in `marks`, and `write_text` already
/// round-tripped every scalar. Folding the sequence into one cell and emitting
/// `cell.ch` would have dropped six of the seven — silently, on the path a copy takes,
/// with the buffer holding text the clipboard does not. `LineRef` therefore carries the
/// pool as well as the ids.
///
/// Both paths, because they are different code: the live grid, and the same line after
/// it has scrolled into history through `LineExtras::pack`.
#[test]
fn copying_a_cluster_yields_every_scalar_live_and_from_history() {
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let mut t = Term::new(20, 4);
    feed(&mut t, family);
    let mut live = String::new();
    t.absolute_line(t.line_range().start)
        .expect("the live line")
        .write_text(0, 20, &mut live);
    assert_eq!(
        live, family,
        "a copy off the live grid lost part of the cluster"
    );

    feed(&mut t, "\r\n");
    for _ in 0..6 {
        feed(&mut t, "x\r\n");
    }
    let oldest = t.line_range().start;
    let mut scrolled = String::new();
    t.absolute_line(oldest)
        .expect("the scrolled-off line is still readable")
        .write_text(0, 20, &mut scrolled);
    assert_eq!(
        scrolled, family,
        "history dropped part of a cluster the grid had kept"
    );
}

/// **The renderer's seam, asserted from the model side.**
///
/// `mt-gpu`'s golden proves the picture and `mt-atlas`'s test proves the ligature; this
/// is the join between them, and it is the one a unit test in either crate cannot see.
/// `fill_row` reads exactly these three things — the id on the cell, the text behind the
/// id, and the column the next character starts at — so if any of them is wrong the
/// glyph pass draws the wrong thing with every test in both crates still green.
#[test]
fn a_cluster_reaches_the_render_seam_whole() {
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let mut t = Term::new(20, 4);
    t.apply_metalterm_profile();
    feed(&mut t, &format!("{family}M"));

    let lead = crate::source::GridSource::cell(&t, 0, 0).expect("the family's lead cell");
    assert_ne!(
        lead.cluster,
        crate::screen::NO_CLUSTER,
        "no id on the lead cell"
    );
    assert_eq!(
        lead.ch, '\u{1F468}',
        "the lead keeps the first scalar as its character"
    );
    assert_eq!(
        lead.marks,
        crate::screen::NO_MARKS,
        "the joiners must be in the cluster, not in `marks` — a cell carrying both takes \
         the stacking path in `fill_row` and draws the parts on top of each other"
    );
    assert_eq!(
        crate::source::GridSource::cluster(&t, lead.cluster),
        family.chars().collect::<Vec<_>>(),
        "the seam resolved the id to something other than the whole sequence"
    );

    // And the fold, read where a program reads it: the next character is at column 2,
    // not at column 8.
    let next = crate::source::GridSource::cell(&t, 2, 0).expect("the letter after it");
    assert_eq!(next.ch, 'M');
    assert_eq!(next.cluster, crate::screen::NO_CLUSTER);
}

/// Reset mode 2027 keeps its legacy attachment decisions, but storage is lossless.
#[test]
fn a_fourth_combining_mark_is_preserved_losslessly() {
    let mut t = Term::new(20, 4);
    let expected = "e\u{0300}\u{0301}\u{0302}\u{0303}";
    feed(&mut t, expected);
    let cell =
        crate::source::GridSource::cell(&t, 0, 0).expect("the base landed on the first cell");
    assert_eq!(
        crate::source::GridSource::cluster(&t, cell.cluster)
            .iter()
            .collect::<String>(),
        expected
    );
}

/// DECRQM's status `0` is defined as **"not recognized"** — xterm's ctlseqs, on
/// `CSI ? Ps ; Pm $ y`: 0 not recognized, 1 set, 2 reset, 3 permanently set, 4
/// permanently reset. So a mode this terminal actually acts on may never answer 0: a
/// program that asks before touching it is told the mode does not exist. The `'p'` arm's
/// own note says what that costs — "tmux and neovim both probe for `?2026` before they
/// use it, and read `0` as 'not supported'".
///
/// **No hardcoded list of implemented modes**, deliberately: a list here would drift from
/// the `'h'`/`'l'` arm the first time someone added a mode, and drift is exactly what this
/// is meant to catch. Which modes we act on is derived instead — a mode whose reported
/// status differs after `h` from after `l` is one we track.
///
/// This is what the oracle could not check. Both reference engines answer `?12` from a
/// constant, so the differential sweep filed it as "no live witness" (A5 in
/// `oracle-divergences.md`); the specification is the witness, and it needs no engine.
#[test]
fn decrqm_never_calls_a_mode_we_act_on_unrecognized() {
    fn status(mode: u16, setter: &str) -> Option<u8> {
        let mut t = Term::new(20, 8);
        if !setter.is_empty() {
            feed(&mut t, &format!("\x1b[?{mode}{setter}"));
        }
        feed(&mut t, &format!("\x1b[?{mode}$p"));
        let reply = String::from_utf8(t.state.reply.clone()).ok()?;
        reply
            .strip_prefix(&format!("\x1b[?{mode};"))?
            .strip_suffix("$y")?
            .parse()
            .ok()
    }

    let mut unowned = Vec::new();
    let mut answered = Vec::new();
    for mode in 1..=2100u16 {
        if status(mode, "h") != Some(0) || status(mode, "l") != Some(0) {
            answered.push(mode);
        }
        // Nothing to be honest about on a mode we do not track.
        if status(mode, "h") == status(mode, "l") {
            continue;
        }
        if status(mode, "") == Some(0) {
            unowned.push(mode);
        }
    }

    // The derived check above has one blind spot, found by injecting the defect rather
    // than by reasoning: delete a mode's DECRQM arm *entirely* and it answers 0 in every
    // state, which is indistinguishable from a mode we never implemented — `h` and `l`
    // agree, so the loop skips it. Pinning the answered set is what catches that. A mode
    // added or dropped here is a deliberate act and should require updating this line.
    assert_eq!(
        answered,
        vec![
            1, 6, 7, 9, 12, 25, 45, 47, 66, 1000, 1002, 1003, 1004, 1006, 1007, 1016, 1045, 1047,
            1048, 1049, 2004, 2026, 2027, 2031, 2048
        ],
        "the set of DEC private modes DECRQM answers for changed. If a mode was added, \
         add it here; if one vanished, its `'p'` arm was dropped while its `'h'`/`'l'` \
         arm stayed — the shape this test exists to catch"
    );

    // `?12` is the one deviation, and it is a design question rather than an oversight:
    // `cursor_blink` is `Option<bool>` because `None` means the user's own setting still
    // owns the cursor, and DECRQM has no status for "no application has claimed this".
    // Recorded rather than quietly fixed — the cost of the current answer is that the
    // same program gets "unsupported" before it touches the mode and "supported" after,
    // so capability appears to change mid-session. See `oracle-divergences.md`, A9.
    assert_eq!(
        unowned,
        vec![12],
        "modes we act on but report as unrecognized. `?12` is the known, recorded one; \
         anything else is a mode whose DECRQM arm was forgotten when it was implemented"
    );
}

#[test]
fn secondary_da_reports_a_terminal_id_and_a_version() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[>c");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert!(reply.starts_with("\x1b[>0;"), "got {reply:?}");
    assert!(reply.ends_with("c"), "got {reply:?}");
}

#[test]
fn device_status_reports_ok() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[5n");
    assert_eq!(t.state.reply, b"\x1b[0n");
}

/// One-based, row first. `readline` divides by the width to find where a prompt
/// wrapped, so an off-by-one here misplaces every wrapped prompt on the machine.
#[test]
fn cursor_position_is_reported_one_based() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[5;9H\x1b[6n");
    assert_eq!(t.state.reply, b"\x1b[5;9R");
}

#[test]
fn the_private_cursor_report_carries_a_page() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[2;3H\x1b[?6n");
    assert_eq!(t.state.reply, b"\x1b[?2;3;1R");
}

#[test]
fn replies_accumulate_in_order() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[5n\x1b[c");
    assert_eq!(t.state.reply, b"\x1b[0n\x1b[?62;22c");
}

/// `vim` sets a bar in insert mode and a block in normal mode. Without DECSCUSR the
/// caret never changes, which is the visible half of this feature.
#[test]
fn decscusr_sets_the_shape_and_the_blink() {
    for (param, shape, blink) in [
        (1, CursorShape::Block, true),
        (2, CursorShape::Block, false),
        (3, CursorShape::Underline, true),
        (4, CursorShape::Underline, false),
        (5, CursorShape::Bar, true),
        (6, CursorShape::Bar, false),
    ] {
        let mut t = term(80, 24);
        feed(&mut t, &format!("\x1b[{param} q"));
        assert_eq!(t.state.cursor_shape, Some(shape), "param {param}");
        assert_eq!(t.state.cursor_blink, Some(blink), "param {param}");
    }
}

/// `0` means "the terminal's own default", which is the *user's* setting — so it
/// clears the override rather than picking a shape of its own.
#[test]
fn decscusr_zero_returns_the_caret_to_the_user_setting() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[5 q");
    assert_eq!(t.state.cursor_shape, Some(CursorShape::Bar));
    feed(&mut t, "\x1b[0 q");
    assert_eq!(t.state.cursor_shape, None, "0 must not pick a shape itself");
}

#[test]
fn a_bare_q_without_the_space_is_not_decscusr() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[2q");
    assert_eq!(
        t.state.cursor_shape, None,
        "DECSCUSR needs the SP intermediate"
    );
}

/// The report is the pinned input's only source once it arrives, so what lands in
/// `edit_line` is what the user sees.
/// Scrolling back moves what every visible row *shows*. A mapping that ignores it
/// answers for the live viewport while `cell()` reads from history, and the two
/// disagree by exactly how far the view was scrolled — which is how the shell's own
/// prompt came to draw through the feed on a scroll, with the pinned input hiding
/// whatever rows happened to sit at its indices instead.
#[test]
fn the_line_mapping_follows_the_scrollback_view() {
    let mut t = term(20, 3);
    t.set_history_limit(64);
    feed(&mut t, "one\r\ntwo\r\nthree\r\nfour\r\nfive");

    let bottom_top = t.line_at_row(0);
    assert_eq!(t.viewport_row(bottom_top), Some(0));

    t.state.screen.scroll_view(2);
    assert_eq!(
        t.line_at_row(0),
        bottom_top - 2,
        "row 0 still claims the live viewport's line"
    );
    // And the inverse agrees, so a semantic point resolves to the row its cells are
    // actually on.
    for row in 0..t.rows() {
        assert_eq!(t.viewport_row(t.line_at_row(row)), Some(row));
    }

    t.state.screen.scroll_to_bottom();
    assert_eq!(t.line_at_row(0), bottom_top);
}

#[test]
fn osc_7784_records_the_line_editor_buffer() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7784;buf;5;cargo build\x07");
    let line = t.edit_line().expect("no buffer was recorded");
    assert_eq!(line.text(), "cargo build");
    assert_eq!(line.cursor(), 5);
    assert_eq!(t.edit_line_revision(), 1);
}

#[test]
fn osc_7784_off_returns_input_ownership_to_the_terminal_grid() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7784;buf;5;cargo build\x07");
    let revision = t.edit_line_revision();
    feed(&mut t, "\x1b]7784;off\x07");
    assert!(t.edit_line().is_none());
    assert_eq!(t.edit_line_revision(), revision + 1);
    // Repeated redraw hooks while the same oversized buffer remains plain are
    // idempotent and cannot churn layout revisions.
    feed(&mut t, "\x1b]7784;off\x07");
    assert_eq!(t.edit_line_revision(), revision + 1);
}

#[test]
fn osc_7784_records_history_ghost_text_without_joining_it_to_the_command() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7784;buf;6;git st;atus --short\x07");
    let line = t.edit_line().expect("no buffer was recorded");
    assert_eq!(line.text(), "git st");
    assert_eq!(line.suggestion(), "atus --short");
}

/// A semicolon inside the command would split the OSC parameter, and a newline would
/// end the string outright — both arrive escaped, and both have to come back whole.
#[test]
fn osc_7784_unescapes_the_separators_it_had_to_encode() {
    let mut t = term(80, 24);
    feed(
        &mut t,
        "\x1b]7784;buf;0;for i in 1 2\\x3bdo echo $i\\ndone\x07",
    );
    assert_eq!(
        t.edit_line().unwrap().text(),
        "for i in 1 2;do echo $i\ndone"
    );
}

/// The revision is what a redraw hangs off. A repeated report — a redraw that was not
/// a keystroke — must not move it, or the chrome layer rebuilds for nothing.
#[test]
fn osc_7784_only_moves_its_revision_when_the_buffer_changes() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7784;buf;2;ls\x07");
    let revision = t.edit_line_revision();
    feed(&mut t, "\x1b]7784;buf;2;ls\x07");
    assert_eq!(
        t.edit_line_revision(),
        revision,
        "an identical report is not news"
    );
    feed(&mut t, "\x1b]7784;buf;3;ls \x07");
    assert_eq!(t.edit_line_revision(), revision + 1);
}

/// A shell that reports nothing — bash, fish, an uninstrumented zsh — must leave the
/// pinned input on its screen-reading fallback rather than pinned to a stale report
/// from whatever ran before it. A new prompt is where that is decided.
#[test]
fn a_new_prompt_forgets_the_reported_buffer() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7784;buf;2;ls\x07");
    assert!(t.edit_line().is_some());
    feed(&mut t, "\x1b]133;A\x07");
    assert!(
        t.edit_line().is_none(),
        "the report outlived its shell's prompt"
    );

    // A shell that does report re-establishes it at once, and an empty buffer is a
    // report like any other — not a reason to fall back.
    feed(&mut t, "\x1b]7784;buf;0;\x07");
    assert_eq!(t.edit_line().map(EditLine::text), Some(""));
}

#[test]
fn osc_7784_ignores_a_subcommand_it_does_not_know() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7784;something;0;ls\x07");
    assert!(t.edit_line().is_none());
}

#[test]
fn osc_7786_records_and_clears_the_virtual_environment() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7786;venv;(work\\x3bcopy)\x07");
    assert_eq!(t.virtual_env(), "(work;copy)");

    // Prompt boundaries retire editable text, not the environment that owns the prompt.
    feed(&mut t, "\x1b]133;A\x07");
    assert_eq!(t.virtual_env(), "(work;copy)");

    feed(&mut t, "\x1b]7786;venv;(work\\x3bcopy)\x07");
    assert_eq!(t.virtual_env(), "(work;copy)");
    feed(&mut t, "\x1b]7786;venv;\x07");
    assert_eq!(t.virtual_env(), "");
}

#[test]
fn osc_7786_ignores_unknown_or_incomplete_shell_context_reports() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7786;venv;(.venv)\x1b\\");
    assert_eq!(t.virtual_env(), "(.venv)");

    feed(&mut t, "\x1b]7786;unknown;(wrong)\x07");
    feed(&mut t, "\x1b]7786\x07");
    assert_eq!(t.virtual_env(), "(.venv)");
}

#[test]
fn ris_clears_shell_context_from_the_previous_program() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7786;venv;(.venv)\x07");
    feed(&mut t, "\x1bc");
    assert_eq!(t.virtual_env(), "");
}

#[test]
fn osc_7_records_the_working_directory() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7;file://host/Users/alex/src\x07");
    assert_eq!(t.state.cwd.as_deref(), Some("/Users/alex/src"));
}

#[test]
fn osc_7_rejects_a_nul_that_could_corrupt_packed_shell_context() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7;file://host/Users/alex/src\x07");
    feed(&mut t, "\x1b]7786;venv;(.venv)\x07");
    feed(&mut t, "\x1b]7;file://host/evil%00cwd\x07");

    assert_eq!(t.state.cwd.as_deref(), Some("/Users/alex/src"));
    assert_eq!(t.virtual_env(), "(.venv)");
    assert_eq!(
        t.state.cwd_marks.len(),
        1,
        "an invalid path entered cwd history even though it was not current"
    );
}

/// Shells percent-encode anything outside the unreserved set, so a directory with a
/// space arrives as `%20`.
#[test]
fn osc_7_decodes_percent_escapes() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7;file://host/Users/alex/my%20code\x07");
    assert_eq!(t.state.cwd.as_deref(), Some("/Users/alex/my code"));
}

#[test]
fn osc_7_keeps_the_directory_for_historical_lines() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7;file://localhost/one\x07old output\r\n");
    feed(&mut t, "\x1b]7;file://localhost/two\x07new prompt");
    assert_eq!(t.state.cwd_at_line(0), Some(("/one", true)));
    assert_eq!(t.state.cwd_at_line(1), Some(("/two", true)));
}

#[test]
fn osc_7_distinguishes_local_and_remote_filesystems() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7;file://localhost/local\x07");
    assert_eq!(t.state.cwd_at_line(0), Some(("/local", true)));
    feed(&mut t, "\x1b]7;file://definitely-remote.invalid/remote\x07");
    assert_eq!(t.state.cwd_at_line(0), Some(("/remote", false)));
}

#[test]
fn a_changed_osc_7_damages_its_row_but_a_duplicate_does_not() {
    let mut t = term(80, 24);
    t.state.screen.take_dirty_rows();
    feed(&mut t, "\x1b]7;file://localhost/one\x07");
    assert_eq!(t.state.screen.take_dirty_rows(), vec![0]);
    feed(&mut t, "\x1b]7;file://localhost/one\x07");
    assert!(t.state.screen.take_dirty_rows().is_empty());
}

#[test]
fn cwd_history_has_a_hard_byte_budget() {
    let mut t = term(80, 24);
    let oversized = "/".repeat(CWD_MARK_BYTES_MAX + 1);
    t.state.record_cwd(oversized.clone(), true);
    assert_eq!(t.state.cwd.as_deref(), Some(oversized.as_str()));
    assert_eq!(t.state.cwd_at_line(0), None);
    assert_eq!(t.state.cwd_mark_bytes, 0);
}

#[test]
fn osc_7_ignores_something_that_is_not_a_file_url() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b]7;https://example.com/x\x07");
    assert_eq!(t.state.cwd, None);
}

#[test]
fn sgr_2_is_a_real_faint_attribute() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[2mx");
    let cell = t.state.screen.cell(0, 0).unwrap();
    assert!(cell.flags & flags::DIM != 0, "SGR 2 set no faint flag");
}

/// Bold and faint are two states of one intensity, not two independent bits. Before
/// this, `1` and `2` each OR'd their own flag in and neither cleared the other, so
/// `\e[1m\e[2m` produced a cell claiming to be bold *and* faint — a state that has no
/// rendering and that neither rio nor wezterm can even represent, both holding
/// intensity as a single enum. Found by the differential oracle's attribute sweep, not
/// by reading the code: `22` clearing both already implied the intended model.
#[test]
fn bold_and_faint_replace_each_other_rather_than_stacking() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[1m\x1b[2ma");
    let faint = t.state.screen.cell(0, 0).unwrap();
    assert!(
        faint.flags & flags::DIM != 0,
        "SGR 2 after SGR 1 set no faint"
    );
    assert_eq!(
        faint.flags & flags::BOLD,
        0,
        "SGR 2 left the earlier bold standing"
    );

    feed(&mut t, "\x1b[1mb");
    let bold = t.state.screen.cell(1, 0).unwrap();
    assert!(
        bold.flags & flags::BOLD != 0,
        "SGR 1 after SGR 2 set no bold"
    );
    assert_eq!(
        bold.flags & flags::DIM,
        0,
        "SGR 1 left the earlier faint standing"
    );
}

/// SGR 5 and SGR 8 were parsed nowhere: `xterm-256color`, which this entry inherits
/// from, declares `blink` and `invis`, so programs emit both and the terminal was
/// dropping them on the floor.
#[test]
fn blink_and_conceal_are_parsed_into_the_cells_spare_byte() {
    for (sgr, want) in [
        ("5", ext_flags::BLINK),
        ("6", ext_flags::BLINK),
        ("8", ext_flags::HIDDEN),
        ("5;8", ext_flags::BLINK | ext_flags::HIDDEN),
    ] {
        let mut t = term(80, 24);
        feed(&mut t, &format!("\x1b[{sgr}mx"));
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert_eq!(cell.ext, want, "SGR {sgr}");
    }
}

/// Each reset takes its own attribute and leaves the other one alone; `SGR 0` takes
/// both, because the pen it installs is a fresh one.
#[test]
fn blink_and_conceal_have_working_resets() {
    for (sgr, want) in [
        ("5;8;25", ext_flags::HIDDEN),
        ("5;8;28", ext_flags::BLINK),
        ("5;8;25;28", 0),
        ("5;8;0", 0),
    ] {
        let mut t = term(80, 24);
        feed(&mut t, &format!("\x1b[{sgr}mx"));
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert_eq!(cell.ext, want, "SGR {sgr}");
    }
}

/// A concealed character is still *there* — the bit says do not draw it, not that the
/// cell is blank. Copying a password prompt has to copy what was typed.
#[test]
fn a_concealed_cell_keeps_its_character() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[8mhunter2");
    let cell = t.state.screen.cell(0, 0).unwrap();
    assert_eq!(cell.ch, 'h');
    assert_eq!(cell.ext & ext_flags::HIDDEN, ext_flags::HIDDEN);
}

/// ECMA-48 calls 22 "normal intensity" — it clears faint as well as bold. Clearing
/// only bold leaves the rest of the line dim.
#[test]
fn sgr_22_clears_faint_as_well_as_bold() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[1;2m\x1b[22mx");
    let cell = t.state.screen.cell(0, 0).unwrap();
    assert_eq!(cell.flags & (flags::BOLD | flags::DIM), 0);
}

#[test]
fn every_underline_style_is_parsed() {
    for (param, want) in [
        (1, UnderlineStyle::Single),
        (2, UnderlineStyle::Double),
        (3, UnderlineStyle::Curly),
        (4, UnderlineStyle::Dotted),
        (5, UnderlineStyle::Dashed),
    ] {
        let mut t = term(80, 24);
        feed(&mut t, &format!("\x1b[4:{param}mx"));
        let cell = t.state.screen.cell(0, 0).unwrap();
        assert!(
            cell.flags & flags::UNDERLINE != 0,
            "4:{param} set no underline"
        );
        assert_eq!(UnderlineStyle::from_flags(cell.flags), want, "4:{param}");
    }
}

/// **G6: every spelling `SGR 58` has, through the parser `38`/`48` already use.**
///
/// The arm calls `extended_colour`, so this is as much a test that the two colours are
/// read by *one* reader as it is a test of the values: a second parser would be free to
/// accept the colon form for the foreground and not here, which is the divergence a
/// shared walk cannot have. The colon form's empty colour-space id (`58:2::r:g:b`) is
/// the spelling neovim actually emits.
#[test]
fn sgr_58_reads_every_form_38_reads() {
    for (name, seq) in [
        ("semicolon truecolour", "\x1b[4;58;2;255;0;0mx"),
        ("colon truecolour", "\x1b[4;58:2::255:0:0mx"),
        ("colon truecolour, no colour space", "\x1b[4;58:2:255:0:0mx"),
    ] {
        let mut t = term(80, 24);
        feed(&mut t, seq);
        assert_eq!(
            t.state.screen.ul_colour_at(0, 0),
            0xff00_00ff,
            "{name}: SGR 58 did not reach the cell"
        );
    }
    // The indexed forms resolve through the *same* palette `38;5;n` does — one
    // `palette_colour`, so `\e[38;5;1m` and `\e[58;5;1m` cannot disagree about index 1.
    for (name, seq) in [
        ("semicolon indexed", "\x1b[4;58;5;1mx"),
        ("colon indexed", "\x1b[4;58:5:1mx"),
    ] {
        let mut t = term(80, 24);
        let want = t.state.ansi[1];
        feed(&mut t, seq);
        assert_eq!(t.state.screen.ul_colour_at(0, 0), want, "{name}");
    }
}

/// SGR 59 clears it, and the three resets that clear it without an arm of their own:
/// `SGR 0`, DECRC, and leaving the alternate screen. Each of those copies a whole
/// `Pen`, which is why the colour was put there — and this is the test that says so.
#[test]
fn sgr_59_and_the_pen_resets_clear_the_underline_colour() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[4;58;2;255;0;0mx\x1b[59my");
    assert_eq!(
        t.state.screen.ul_colour_at(0, 0),
        0xff00_00ff,
        "the fixture must set one"
    );
    assert_eq!(
        t.state.screen.ul_colour_at(1, 0),
        NO_UL_COLOUR,
        "SGR 59 did not clear it"
    );

    let mut t = term(80, 24);
    feed(&mut t, "\x1b[4;58;2;255;0;0mx\x1b[0m\x1b[4my");
    assert_eq!(
        t.state.screen.ul_colour_at(1, 0),
        NO_UL_COLOUR,
        "SGR 0 did not clear it"
    );

    // DECSC with no colour, set one, DECRC: the restore must take the colour away.
    let mut t = term(80, 24);
    feed(&mut t, "\x1b7\x1b[4;58;2;255;0;0mx\x1b8y");
    assert_eq!(
        t.state.screen.ul_colour_at(0, 0),
        NO_UL_COLOUR,
        "DECRC restored a pen that still carried the colour — `y` overwrote `x`"
    );
}

/// **The colour is a property of the cell, not of the run**, which is what makes it
/// survive in the buffer at all — and the bulk print path is where that could quietly
/// stop being true. `flush_print_run` refuses the run while a colour is set, exactly as
/// it refuses one while a hyperlink is open, so this is the test that the refusal is
/// wired: without it every character after the first would land on the fast path and
/// reach the screen with no colour on it.
#[test]
fn a_run_of_characters_all_carry_the_underline_colour() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[4;58;2;0;255;0mabcdefgh");
    for col in 0..8 {
        assert_eq!(
            t.state.screen.ul_colour_at(col, 0),
            0x00ff_00ff,
            "column {col} of the run lost the colour — the bulk path took it"
        );
    }
    // And the run resumes once the colour is cleared, with nothing left behind.
    feed(&mut t, "\x1b[59m\r\nijkl");
    for col in 0..4 {
        assert_eq!(
            t.state.screen.ul_colour_at(col, 1),
            NO_UL_COLOUR,
            "column {col}"
        );
    }
}

/// A bare SGR 4 carries no sub-parameter. Reading it back as `Single` is what keeps
/// every consumer free of a special case.
#[test]
fn a_bare_underline_reads_back_as_single() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[4mx");
    let cell = t.state.screen.cell(0, 0).unwrap();
    assert!(cell.flags & flags::UNDERLINE != 0);
    assert_eq!(
        UnderlineStyle::from_flags(cell.flags),
        UnderlineStyle::Single
    );
}

/// C2: the counters count damage *events*, not calls and not dirty rows.
///
/// The distinction is the whole point. A redraw that revisits a row it already dirtied
/// this batch has not damaged it twice, and a counter that said otherwise would grow
/// with how a program happens to paint rather than with what changed. Asserted both
/// ways so neither reading can drift: writing the same row again adds writes and no
/// damage; touching a second row adds both.
#[test]
fn damage_counts_transitions_and_writes_count_cells() {
    let mut t = term(8, 3);
    t.state.screen.begin_batch();
    feed(&mut t, "ab");
    let first = t.state.screen.counters();
    assert_eq!(first.batches, 1, "one batch was begun");
    assert!(first.cell_writes >= 2, "two cells were written");
    assert_eq!(first.rows_damaged, 1, "one row went from clean to dirty");

    feed(&mut t, "\rcd");
    let same_row = t.state.screen.counters();
    assert!(
        same_row.cell_writes > first.cell_writes,
        "rewriting the row is more cell writes"
    );
    assert_eq!(
        same_row.rows_damaged, first.rows_damaged,
        "the row was already dirty, so it was not damaged a second time"
    );

    feed(&mut t, "\r\nef");
    assert_eq!(
        t.state.screen.counters().rows_damaged,
        first.rows_damaged + 1,
        "a second row is a second damage event"
    );
}

/// GPU-19: the test above never calls `take_dirty_rows_into`, so `rows_damaged` and a
/// naive *currently-dirty-row* count are numerically identical across its whole
/// scenario — an injection replacing the cumulative counter with
/// `self.dirty.iter().filter(|d| **d).count()` left it green. `take_dirty_rows_into`
/// (`screen.rs`) does `dirty.fill(false)` and leaves `self.counters` untouched, so
/// re-dirtying a row after it has been taken is where the two readings split: the
/// transition count keeps climbing, a dirty-row count resets to what is dirty *now*.
#[test]
fn damage_counts_transitions_across_a_take_not_the_rows_dirty_right_now() {
    let mut t = term(8, 3);
    t.state.screen.begin_batch();
    feed(&mut t, "ab");
    assert_eq!(
        t.state.screen.counters().rows_damaged,
        1,
        "one row went from clean to dirty"
    );

    let mut taken = Vec::new();
    t.state.screen.take_dirty_rows_into(&mut taken);
    assert_eq!(taken, vec![0], "row 0 was the one damaged");
    // Nothing is dirty right now — a reader counting the `dirty` bitmap directly
    // would read 0 here, same as `rows_damaged` before anything happened at all.

    feed(&mut t, "\rcd");
    assert_eq!(
        t.state.screen.counters().rows_damaged,
        2,
        "rows_damaged must count the SECOND clean-to-dirty transition on row 0, not \
         collapse to the 1 row that is dirty right now — a reader over `self.dirty` \
         cannot see the take that happened in between"
    );
}

/// B5: a row a scroll exposes carries the pen, so it is underlined across its width.
///
/// Both reference engines do this and we did not — 15096 cells over 2000 seeds, visible
/// to the eye as a scrolled-in line that should be underlined and is blank.
#[test]
fn a_row_scrolled_in_under_an_underlining_pen_is_underlined() {
    let mut t = term(8, 3);
    // Fill the screen so the next line feed has to scroll it.
    feed(&mut t, "a\r\nb\r\nc");
    feed(&mut t, "\x1b[4m\r\n");
    let exposed = t.rows() - 1;
    for col in 0..t.cols() {
        let cell = t.state.screen.cell(col, exposed).unwrap();
        assert!(
            cell.flags & flags::UNDERLINE != 0,
            "column {col} of the scrolled-in row lost the pen's underline"
        );
    }
}

/// The other side of B5, and the expensive one: an **erase** must not carry the pen.
///
/// Carrying it here as well looked like the same rule and cost 13296 cells against both
/// engines — every one of them us underlining where `rio` and `wezterm` agree there is
/// no underline. The two halves were separated by running the oracle on each alone.
/// The pen sets a background as well as an underline on purpose. `Screen::cell` reports
/// `None` for a cell with no glyph, no background and no decoration, so erasing under a
/// bare underline would leave nothing to look at and the assertion would pass whatever
/// the code did. With a background the cell is there — and the two halves of the answer
/// are then visible in one place: the background travelled, the underline did not.
#[test]
fn an_explicit_erase_carries_the_pens_background_but_not_its_underline() {
    let mut t = term(8, 3);
    feed(&mut t, "abcdefgh");
    feed(&mut t, "\x1b[4;41m\x1b[1;1H\x1b[K");
    for col in 0..t.cols() {
        let cell = t
            .state
            .screen
            .cell(col, 0)
            .unwrap_or_else(|| panic!("column {col} kept no background from the erase"));
        assert_eq!(
            cell.flags & flags::UNDERLINE,
            0,
            "column {col} took an underline from an erase, which no engine does"
        );
    }
}

/// A blank inherits presentation, never structure — the guard against the obvious
/// over-correction of reusing `ATTR_MASK`, which carries `WIDE`, `WIDE_TRAIL`,
/// `CURSOR_CELL` and `DEFAULT_FG` along with the attributes.
#[test]
fn a_blank_cannot_inherit_a_structural_bit() {
    let smuggled = flags::WIDE | flags::WIDE_TRAIL | flags::CURSOR_CELL | flags::DEFAULT_FG;
    let blank = Blank::new(7, smuggled | flags::UNDERLINE, 0);
    assert_eq!(blank.flags & smuggled, 0, "a structural bit rode along");
    assert_ne!(
        blank.flags & flags::UNDERLINE,
        0,
        "the attribute was dropped"
    );
}

/// `4:0` is off, not a style — so it cannot simply OR the flag in.
#[test]
fn underline_zero_turns_it_off() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[4:3m\x1b[4:0mx");
    let cell = t.state.screen.cell(0, 0).unwrap();
    assert_eq!(
        cell.flags & flags::UNDERLINE,
        0,
        "4:0 must clear the underline"
    );
}

/// An unknown style still means "this text is marked". Dropping it would lose that.
#[test]
fn an_unknown_underline_style_still_underlines() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[4:9mx");
    let cell = t.state.screen.cell(0, 0).unwrap();
    assert!(cell.flags & flags::UNDERLINE != 0);
    assert_eq!(
        UnderlineStyle::from_flags(cell.flags),
        UnderlineStyle::Single
    );
}

/// SGR 24 has to take the style with it, or the next bare `4` inherits a curl.
#[test]
fn sgr_24_clears_the_style_as_well_as_the_flag() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[4:3m\x1b[24m\x1b[4mx");
    let cell = t.state.screen.cell(0, 0).unwrap();
    assert_eq!(
        UnderlineStyle::from_flags(cell.flags),
        UnderlineStyle::Single,
        "a curl leaked through 24 into the next plain underline"
    );
}

#[test]
fn overline_is_set_and_cleared() {
    let mut t = term(80, 24);
    feed(&mut t, "\x1b[53mx\x1b[55my");
    assert!(t.state.screen.cell(0, 0).unwrap().flags & flags::OVERLINE != 0);
    assert_eq!(
        t.state.screen.cell(1, 0).unwrap().flags & flags::OVERLINE,
        0
    );
}

/// The style lives in bits the mask has to carry, or it is stripped on write — the
/// mistake `DIM` already made once in this file.
#[test]
fn the_style_bits_survive_the_attribute_mask() {
    assert_eq!(
        crate::screen::ATTR_MASK & flags::UNDERLINE_STYLE_MASK,
        flags::UNDERLINE_STYLE_MASK
    );
    assert_eq!(crate::screen::ATTR_MASK & flags::OVERLINE, flags::OVERLINE);
}

#[test]
fn osc_52_decodes_a_clipboard_write() {
    let mut t = Term::new(20, 5);
    // "hello" in base64.
    feed(&mut t, "\x1b]52;c;aGVsbG8=\x07");
    assert_eq!(t.state.clipboard_request.as_deref(), Some("hello"));
}

/// A read request would let anything that can write to the tty exfiltrate the
/// clipboard, so it is not answered.
#[test]
fn osc_52_does_not_answer_a_read_request() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "\x1b]52;c;?\x07");
    assert_eq!(t.state.clipboard_request, None);
}

#[test]
fn osc_52_rejects_payloads_that_are_not_base64() {
    let mut t = Term::new(20, 5);
    feed(&mut t, "\x1b]52;c;not base64!!\x07");
    assert_eq!(t.state.clipboard_request, None);
}

#[test]
fn osc_8_opens_and_closes_a_link_without_printing_it() {
    let mut t = Term::new(40, 5);
    feed(&mut t, "\x1b]8;;https://example.com\x07text\x1b]8;;\x07");

    assert_eq!(t.state.link_id, NO_LINK, "the empty uri closes the link");
    let line: String = (0..4).map(|c| t.cell(c, 0).map_or(' ', |x| x.ch)).collect();
    assert_eq!(line, "text", "the uri leaked into the grid");
}

#[test]
fn osc_8_remembers_the_uri_while_the_link_is_open() {
    let mut t = Term::new(40, 5);
    feed(&mut t, "\x1b]8;;https://example.com\x07");
    let id = t.state.link_id;
    assert_ne!(id, NO_LINK);
    assert_eq!(t.state.links.uri(id), Some("https://example.com"));
}

/// B4: the link has to reach the **cell**, not just the parser.
///
/// Everything else here is downstream of this one property — a click has nothing to
/// hit-test until the cells under the text know which link they belong to.
#[test]
fn osc_8_puts_its_link_on_the_cells_it_covers() {
    let mut t = Term::new(40, 5);
    feed(&mut t, "a\x1b]8;;https://example.com\x07link\x1b]8;;\x07b");

    // Column 0 is the 'a' before the sequence, columns 1..5 are "link", column 5 the
    // 'b' after it closed.
    assert_eq!(t.state.screen.link_span(0, 0), None, "text before the link");
    assert_eq!(t.state.screen.link_span(5, 0), None, "text after it closed");
    let (first, last, id) = t
        .state
        .screen
        .link_span(2, 0)
        .expect("a cell inside the link belongs to it");
    assert_eq!((first, last), (1, 4), "the run covers exactly \"link\"");
    assert_eq!(t.state.links.uri(id), Some("https://example.com"));
}

/// Overwriting linked text must take the link with it — otherwise the click opens a
/// URL for characters that are no longer on the screen.
#[test]
fn overwriting_a_linked_cell_drops_its_link() {
    let mut t = Term::new(40, 5);
    feed(&mut t, "\x1b]8;;https://example.com\x07link\x1b]8;;\x07");
    assert!(t.state.screen.link_span(0, 0).is_some());

    feed(&mut t, "\r\x1b[Kplain");
    assert_eq!(
        t.state.screen.link_span(0, 0),
        None,
        "the erased row kept a link to text it no longer shows"
    );
}

/// The id rides the cell into **history** too, and that was the one path of the four
/// with no witness anywhere: making `push_history` carry `None` left every target of
/// mt-core, mt-gpu and the oracle green (R1-10, `LEDGER.md:211`).
///
/// The gap is structural rather than accidental. The oracle's link axis walks
/// `0..rows` and reads each cell at `view_offset == 0` — the viewport, never the
/// scrollback — so it *cannot* see a link lost on its way down, whatever the corpus
/// does. And the OSC 8 tests here all sit on a five-row grid with one short line, so
/// none of them ever drives a linked row off the top. The ids are consumed from history
/// (`view_link_span`), so a click on a scrolled-off link is the live consequence.
#[test]
fn a_hyperlink_survives_the_scroll_into_history() {
    let mut t = Term::new(40, 5);
    feed(&mut t, "\x1b]8;;https://example.com\x07link\x1b]8;;\x07");
    let before = t
        .state
        .screen
        .link_span(0, 0)
        .expect("the link was written");

    // Off the top of the screen. The line keeps its absolute number as it goes.
    for _ in 0..8 {
        feed(&mut t, "\r\n");
    }
    assert!(
        t.state.screen.scrollback_len() > 0,
        "nothing scrolled off, so this never reached history"
    );

    let after = t
        .state
        .screen
        .link_span(0, 0)
        .expect("the id was dropped on the row's way into history");
    assert_eq!(
        after, before,
        "the scroll into history changed the link's run"
    );
    assert_eq!(t.state.links.uri(after.2), Some("https://example.com"));
}

/// A hyperlink survives the resize that rewraps the line it sits on.
///
/// This is the case that actually broke while B4 was being written, and it broke
/// silently: `reflow` empties both side arrays before laying the rewrapped rows back
/// down, and `write_reflowed_row` restored the marks but not the ids. The text came
/// back looking perfect with every link on the screen dead — and the model's own URI
/// table still listed them, so nothing anywhere said a thing was wrong. A resize is
/// not an exotic event; it is what happens when the window is dragged.
#[test]
fn a_hyperlink_survives_the_resize_that_rewraps_its_line() {
    let mut t = Term::new(20, 5);
    feed(
        &mut t,
        "\x1b]8;;https://example.com/a\x07one two three four\x1b]8;;\x07",
    );
    let before = t
        .state
        .screen
        .link_span(0, 0)
        .expect("the link was written");

    // Narrow enough that the line has to wrap, which is what makes this a rewrap
    // rather than a truncation.
    t.resize(10, 5);

    let (_, _, id) = t
        .state
        .screen
        .link_span(0, 0)
        .expect("the rewrap dropped the link off the first row");
    assert_eq!(t.state.links.uri(id), Some("https://example.com/a"));
    assert_eq!(id, before.2, "the same link, not a re-interned one");
    // And the half that moved onto the next row kept it too.
    let (_, _, wrapped) = t
        .state
        .screen
        .link_span(0, 1)
        .expect("the continuation row lost the link");
    assert_eq!(wrapped, id);
}

/// The lazy half: a session that never sees OSC 8 pays nothing for the feature.
#[test]
fn a_session_without_links_allocates_nothing_for_them() {
    let mut t = Term::new(200, 50);
    feed(&mut t, "ordinary output\r\nand more of it\r\n");
    assert_eq!(t.state.screen.link_storage_bytes(), 0);
    assert!(t.state.links.is_empty());
}
