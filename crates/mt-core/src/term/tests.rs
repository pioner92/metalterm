use super::*;

fn term(cols: u16, rows: u16) -> Term {
    Term::new(cols, rows)
}

/// Drains the reply buffer, so a test that sends several queries reads each answer on
/// its own rather than the running concatenation of all of them.
fn reply(t: &mut Term) -> String {
    let out = String::from_utf8(t.state.reply.clone()).expect("replies are ASCII");
    t.state.reply.clear();
    out
}

/// Every way out of a printable run, each checked to have taken the run with it.
///
/// D1 collects printed characters and writes them in one pass, which is only correct
/// if every `Perform` method that is not `print` empties the buffer before it does
/// anything. There are seven of them plus the end of `advance`, and a missed one does
/// not crash — it silently reorders, applying a sequence to the screen as it was
/// before the text that preceded it. Each case below is built so that order is the
/// only thing it can be measuring.
#[test]
fn a_printable_run_is_written_before_anything_that_is_not_one() {
    // `execute` — the run has to land before the line feed moves off it.
    let mut t = term(20, 4);
    t.advance(b"abc\r\ndef", 0);
    assert_eq!(line(&t, 0), "abc", "execute");
    assert_eq!(line(&t, 1), "def", "execute");

    // `csi_dispatch` — an erase applied to a screen that has not seen the text yet
    // would leave all six characters standing.
    let mut t = term(20, 4);
    t.advance(b"abcdef\x1b[3D\x1b[K", 0);
    assert_eq!(line(&t, 0), "abc", "csi_dispatch");

    // `esc_dispatch` — DECSC saves a cursor that must already be past the text.
    let mut t = term(20, 4);
    t.advance(b"abc\x1b7\r\nxyz\x1b8Q", 0);
    assert_eq!(line(&t, 0), "abcQ", "esc_dispatch");

    // `osc_dispatch` — the title carries no screen change, so what is asserted is that
    // the text either side of it is not reordered across it.
    let mut t = term(20, 4);
    t.advance(b"abc\x1b]0;title\x07def", 0);
    assert_eq!(line(&t, 0), "abcdef", "osc_dispatch");

    // `hook` / `put` / `unhook` — a DCS between two runs, same question.
    let mut t = term(20, 4);
    t.advance(b"abc\x1bP0;1|junk\x1b\\def", 0);
    assert_eq!(line(&t, 0), "abcdef", "dcs");

    // The end of `advance`, which is not a `Perform` method at all: a run that the
    // stream simply stopped on has to be on the screen when `advance` returns.
    let mut t = term(20, 4);
    t.advance(b"abc", 0);
    assert_eq!(line(&t, 0), "abc", "end of advance");

    // And a run split across two `advance` calls joins up, since the buffer is emptied
    // at the boundary rather than carried over it.
    let mut t = term(20, 4);
    t.advance(b"ab", 0);
    t.advance(b"cd", 0);
    assert_eq!(line(&t, 0), "abcd", "across a batch boundary");
}

/// The plain text of a row, trailing blanks trimmed.
fn line(t: &Term, row: u16) -> String {
    let s: String = (0..t.cols())
        .map(|c| t.cell(c, row).map_or(' ', |x| x.ch))
        .collect();
    s.trim_end().to_string()
}

fn feed(t: &mut Term, bytes: &str) {
    t.advance(bytes.as_bytes(), 1000);
}

#[test]
fn plain_text_lands_on_the_first_row() {
    let mut t = term(20, 5);
    feed(&mut t, "hello");
    assert_eq!(line(&t, 0), "hello");
    assert_eq!(t.cursor(), (5, 0));
}

#[test]
fn carriage_return_and_line_feed_move_correctly() {
    let mut t = term(20, 5);
    feed(&mut t, "abc\r\ndef");
    assert_eq!(line(&t, 0), "abc");
    assert_eq!(line(&t, 1), "def");
}

/// Deferred wrap. Writing exactly `cols` characters must leave the cursor on the
/// last column, not scroll — otherwise every full-width line eats a blank row.
#[test]
fn a_full_width_line_does_not_wrap_until_one_more_character() {
    let mut t = term(5, 3);
    feed(&mut t, "abcde");
    assert_eq!(line(&t, 0), "abcde");
    assert_eq!(line(&t, 1), "", "wrapped too early");
    feed(&mut t, "f");
    assert_eq!(line(&t, 1), "f");
}

#[test]
fn line_feed_after_a_pending_wrap_moves_only_one_row() {
    let mut t = term(5, 4);
    feed(&mut t, "abcde\nX");
    assert_eq!(line(&t, 0), "abcde");
    assert_eq!(line(&t, 1), "    X");
    assert_eq!(
        line(&t, 2),
        "",
        "LF applied both deferred wrap and line feed"
    );
}

/// B3, decided 2026-08-15: `CSI K` on the deferred-wrap column keeps the character.
///
/// A program fills the row exactly and then erases to end of line. The cursor has not
/// wrapped yet — DEC STD 070 leaves it on the last column with the wrap deferred — so
/// reading the spec literally, `EL 0` erases *from* that column and the character just
/// printed disappears. We used to do exactly that, and it was the whole of the oracle's
/// 171 divergences from `rio` over 2000 seeds.
///
/// **We know, and we chose otherwise.** Seven engines start the erase one column later,
/// four of them measured directly rather than taken from a mailing list: `rio` and
/// `wezterm` through the oracle, Ghostty and Warp through a probe on the shipped builds
/// (`oracle-divergences.md`, B3). None of them is careless about the wrap itself — all
/// park the cursor on the last column as the spec says, then special-case `EL`. The
/// conformance nobody can observe lost to the eaten character everybody can.
#[test]
fn erase_to_end_of_line_spares_the_deferred_wrap_column() {
    let mut t = Term::new(5, 3);
    feed(&mut t, "abcde");
    // The wrap is deferred: still on row 0, still on the last column.
    assert_eq!((t.state.col, t.state.row), (4, 0));

    feed(&mut t, "\x1b[K");
    let row: String = (0..5).map(|c| t.cell(c, 0).map_or(' ', |x| x.ch)).collect();
    assert_eq!(
        row, "abcde",
        "the 'e' the program printed survives — the symptom alacritty#6159 reported, \
         and mt-core no longer has it"
    );
}

/// The other half of B3: without a pending wrap, `EL 0` still erases from the cursor.
///
/// Guards the obvious over-correction — sparing the cursor column unconditionally would
/// break every ordinary redraw, and no assertion above would notice.
#[test]
fn erase_to_end_of_line_still_takes_the_cursor_column_mid_row() {
    let mut t = Term::new(5, 3);
    feed(&mut t, "abcde\x1b[1;3H");
    assert!(!t.state.wrap_pending, "cursor was addressed, so no wrap is pending");

    feed(&mut t, "\x1b[K");
    let row: String = (0..5).map(|c| t.cell(c, 0).map_or(' ', |x| x.ch)).collect();
    assert_eq!(row, "ab   ", "erase runs from the cursor column inclusive");
}

#[test]
fn backspace_over_a_pending_wrap_stays_on_the_row() {
    let mut t = term(5, 3);
    feed(&mut t, "abcde\x08X");
    // The property this test's name guards — a backspace at a full row's last column
    // does not wrap back to the *previous* row — is unchanged, and no oracle does that
    // either. What moved is where the `X` lands: until row R4b-02 the backspace spent
    // itself on the deferred wrap and left the column alone, giving `abcdX` and
    // destroying the `e`. It now steps back as well, as all three oracles do.
    assert_eq!(
        line(&t, 0),
        "abcXe",
        "backspace after a full row misbehaved"
    );
    assert_eq!(line(&t, 1), "");
}

#[test]
fn cursor_addressing_is_one_based() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[3;5HX");
    assert_eq!(t.cell(4, 2).unwrap().ch, 'X');
}

#[test]
fn erase_in_line_clears_the_right_span() {
    let mut t = term(10, 3);
    feed(&mut t, "abcdefghij");
    feed(&mut t, "\x1b[1;4H\x1b[K"); // cursor to col 4, erase to end
    assert_eq!(line(&t, 0), "abc");
}

#[test]
fn erase_in_display_clears_below() {
    let mut t = term(10, 3);
    feed(&mut t, "aaa\r\nbbb\r\nccc");
    feed(&mut t, "\x1b[2;1H\x1b[J");
    assert_eq!(line(&t, 0), "aaa");
    assert_eq!(line(&t, 1), "");
    assert_eq!(line(&t, 2), "");
}

#[test]
fn erase_scrollback_drops_saved_lines_without_clearing_the_visible_display() {
    let mut t = term(10, 3);
    feed(&mut t, "history-1\r\nhistory-2\r\nhistory-3\r\nvisible");
    assert!(
        t.state.screen.scrollback_len() >= 1,
        "the setup produced no saved lines"
    );
    let visible = (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>();
    feed(&mut t, "\x1b[3J");
    assert_eq!(
        t.state.screen.scrollback_len(),
        0,
        "ED 3 ignored the saved lines"
    );
    assert_eq!(
        (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>(),
        visible,
        "ED 3 altered the live display"
    );
}

#[test]
fn unknown_erase_modes_are_ignored() {
    let mut t = term(10, 3);
    feed(&mut t, "visible");
    feed(&mut t, "\x1b[99J\x1b[99K");
    assert_eq!(line(&t, 0), "visible");
}

#[test]
fn scrolling_at_the_bottom_shifts_content_up() {
    let mut t = term(10, 3);
    feed(&mut t, "one\r\ntwo\r\nthree\r\nfour");
    assert_eq!(line(&t, 0), "two");
    assert_eq!(line(&t, 1), "three");
    assert_eq!(line(&t, 2), "four");
}

/// DECSTBM. htop and tmux both depend on a scroll region confining the scroll.
#[test]
fn a_scroll_region_confines_scrolling() {
    let mut t = term(10, 5);
    feed(&mut t, "L0\r\nL1\r\nL2\r\nL3\r\nL4");
    // Region rows 2..4 (1-based), i.e. index 1..=3.
    feed(&mut t, "\x1b[2;4r");
    feed(&mut t, "\x1b[4;1H\n"); // at the region bottom, line feed
    assert_eq!(line(&t, 0), "L0", "row outside the region moved");
    assert_eq!(line(&t, 1), "L2");
    assert_eq!(line(&t, 2), "L3");
    assert_eq!(line(&t, 3), "");
    assert_eq!(line(&t, 4), "L4", "row below the region moved");
}

#[test]
fn reverse_index_at_the_top_scrolls_down() {
    let mut t = term(10, 3);
    feed(&mut t, "a\r\nb\r\nc");
    feed(&mut t, "\x1b[1;1H\x1bM");
    assert_eq!(line(&t, 0), "");
    assert_eq!(line(&t, 1), "a");
    assert_eq!(line(&t, 2), "b");
}

#[test]
fn insert_and_delete_characters_shift_the_row() {
    let mut t = term(10, 2);
    feed(&mut t, "abcdef");
    feed(&mut t, "\x1b[1;3H\x1b[2P"); // delete 2 at col 3
    assert_eq!(line(&t, 0), "abef");
    feed(&mut t, "\x1b[1;3H\x1b[2@"); // insert 2 at col 3
    assert_eq!(line(&t, 0), "ab  ef");
}

#[test]
fn sgr_sets_and_resets_colour() {
    let mut t = term(10, 2);
    feed(&mut t, "\x1b[31mR\x1b[0mN");
    assert_eq!(t.cell(0, 0).unwrap().fg, default_theme().ansi()[1]);
    assert_eq!(t.cell(1, 0).unwrap().fg, default_theme().fg);
}

/// A CSI is identified by its private/intermediate bytes as well as its final.
/// Codex sends this real xterm modifyOtherKeys control during startup. Treating the
/// final `m` alone as SGR resets the pen the application was already drawing with.
#[test]
fn modify_other_keys_is_not_reinterpreted_as_sgr() {
    let mut t = term(10, 2);
    feed(&mut t, "\x1b[3;31m\x1b[>4;0mX");
    let cell = t.cell(0, 0).expect("the marker");
    assert_eq!(cell.fg, default_theme().ansi()[1]);
    assert_ne!(cell.flags & flags::ITALIC, 0);
}

/// XTSMGRAPHICS ends in `S`, just like ANSI scroll-up. A capability probe must not
/// move the viewport when the terminal does not implement the graphics protocol.
#[test]
fn a_private_graphics_query_is_not_reinterpreted_as_scroll_up() {
    let mut t = term(10, 3);
    feed(&mut t, "one\r\ntwo\r\nthree\x1b[?1;1;0S");
    assert_eq!(
        (line(&t, 0), line(&t, 1), line(&t, 2)),
        ("one".into(), "two".into(), "three".into())
    );
}

/// ECMA SL has a space intermediate and the same final as ICH. Until SL is
/// implemented it must be ignored, not silently insert blanks into a TUI row.
#[test]
fn shift_left_is_not_reinterpreted_as_insert_character() {
    let mut t = term(10, 2);
    feed(&mut t, "abcdef\x1b[1;3H\x1b[2 @");
    assert_eq!(line(&t, 0), "abcdef");
    assert_eq!(t.cursor(), (2, 0));
}

/// DECALN is `ESC # 8`; it is not DECRC (`ESC 8`). An unsupported alignment test
/// must not jump back to an unrelated saved cursor position.
#[test]
fn decaln_is_not_reinterpreted_as_restore_cursor() {
    let mut t = term(10, 4);
    feed(&mut t, "\x1b[1;1H\x1b7\x1b[3;4H\x1b#8");
    assert_eq!(t.cursor(), (3, 2));
}

/// Regression net for the whole collision class, not only the four protocols that
/// exposed it first. A private marker makes these different controls even when the
/// final byte happens to match an ANSI cursor/edit/scroll/SGR operation.
#[test]
fn unsupported_private_csi_controls_never_alias_standard_screen_operations() {
    let controls = [
        "\x1b[>2A",
        "\x1b[>2B",
        "\x1b[>2C",
        "\x1b[>2D",
        "\x1b[>2G",
        "\x1b[>2`",
        "\x1b[>2d",
        "\x1b[>2;2H",
        "\x1b[>2;2f",
        "\x1b[>2J",
        "\x1b[>2K",
        "\x1b[>2L",
        "\x1b[>2M",
        "\x1b[>2P",
        "\x1b[>2@",
        "\x1b[>2X",
        "\x1b[>2S",
        "\x1b[>2T",
        "\x1b[>0m",
        "\x1b[>2b",
        "\x1b[>3g",
        "\x1b[>2I",
        "\x1b[>2Z",
    ];

    for control in controls {
        let mut t = term(10, 4);
        feed(&mut t, "one\r\ntwo\r\nthree\r\nfour");
        feed(&mut t, "\x1b[2;4H\x1b[3;31m\x1bH");
        let before_lines = (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>();
        let before_cursor = t.cursor();
        let before_pen = t.state.pen;
        let before_tabs = t.state.tab_stops.clone();
        let before_history = t.state.screen.scrollback_len();

        feed(&mut t, control);

        assert_eq!(
            (0..t.rows()).map(|row| line(&t, row)).collect::<Vec<_>>(),
            before_lines,
            "{control:?} changed cells"
        );
        assert_eq!(t.cursor(), before_cursor, "{control:?} moved the cursor");
        assert_eq!(t.state.pen, before_pen, "{control:?} changed SGR state");
        assert_eq!(
            t.state.tab_stops, before_tabs,
            "{control:?} changed tab stops"
        );
        assert_eq!(
            t.state.screen.scrollback_len(),
            before_history,
            "{control:?} changed history"
        );
    }
}

/// `vte` can still dispatch a final byte after its fixed parameter storage
/// overflows, marking the sequence `ignore=true`. The final must not execute with a
/// truncated/default parameter list — malformed output is not a cursor command.
#[test]
fn an_overlong_csi_parameter_list_is_ignored_as_a_whole() {
    let mut t = term(10, 5);
    feed(&mut t, "\x1b[4;4H");
    let before = t.cursor();
    let sequence = format!("\x1b[{}A", "1;".repeat(64));
    feed(&mut t, &sequence);
    assert_eq!(t.cursor(), before);
}

/// **The same rule at the control function's own arity rather than at vte's — `R4c-01`.**
///
/// The test above measures the *32-parameter* overflow, which is the only arity `vte`
/// enforces and was the only one we had: `CSI 3;5;1 H` has three parameters, `CUP` takes
/// two, and we honoured it as a `CUP` while wezterm, qwertty and libghostty all dropped
/// the sequence. The threshold this pins is one filler, not thirty-one.
///
/// Both halves, because the negative one is what keeps the change narrow: a **variadic**
/// final takes as many parameters as it is given, and rejecting one of those would be a
/// new defect rather than a fix. `semantics.rs`'s `a7_a_surplus_parameter_…` measures the
/// same rule against the other lineages.
#[test]
fn a_surplus_parameter_on_a_fixed_arity_final_drops_the_sequence() {
    // The caret cases, at one filler past the arity.
    for (name, bytes) in [
        ("CUP takes two", "\x1b[3;5;1H"),
        ("CUP, two surplus", "\x1b[3;5;1;1H"),
        ("CHA takes one", "\x1b[5;1G"),
        ("CUU takes one", "\x1b[2;1A"),
    ] {
        let mut t = term(10, 5);
        feed(&mut t, "\x1b[3;3H");
        let before = t.cursor();
        feed(&mut t, bytes);
        assert_eq!(t.cursor(), before, "{name}: a surplus parameter still moved the caret");
    }

    // The two that change content, which is why the row carried a severity.
    let mut t = term(10, 5);
    feed(&mut t, "abcde\x1b[1;1H\x1b[2;1@");
    assert_eq!(line(&t, 0), "abcde", "a surplus parameter on ICH still shifted the row");

    let mut t = term(10, 5);
    feed(&mut t, "abcde\x1b[1;3H\x1b[0;1K");
    assert_eq!(line(&t, 0), "abcde", "a surplus parameter on EL still erased");

    // **The negative half.** A variadic final is untouched — three parameters on `SGR` are
    // a parameter *list*, and every lineage takes them.
    let mut plain = term(10, 5);
    feed(&mut plain, "X");
    let mut styled = term(10, 5);
    feed(&mut styled, "\x1b[1;4;31mX");
    assert_eq!(line(&styled, 0), "X", "SGR with three parameters was rejected; it is variadic");
    assert_ne!(
        styled.cell(0, 0).map(|c| c.fg),
        plain.cell(0, 0).map(|c| c.fg),
        "SGR 31 never reached the pen — the variadic half was gated"
    );
    assert_ne!(
        styled.cell(0, 0).map(|c| c.flags),
        plain.cell(0, 0).map(|c| c.flags),
        "SGR 4 never reached the pen — only the first parameter was read"
    );

    // And the arity applies to the *standard* form only: `CSI ? … h` is a mode list, so a
    // third parameter there is ordinary. Read through the behaviour rather than the flag:
    // autowrap off, then a three-mode `SM` that turns it back on.
    let mut t = term(5, 4);
    feed(&mut t, "\x1b[?7l");
    feed(&mut t, "abcdefg");
    assert_eq!(line(&t, 1), "", "the control failed: autowrap was still on");
    feed(&mut t, "\x1b[?1;7;25h\x1b[2J\x1b[1;1Habcdefg");
    assert_eq!(line(&t, 1), "fg", "a private mode list was rejected as surplus parameters");
}

/// `⌘K` keeps the prompt row and takes everything else — screen and history both.
#[test]
fn clearing_keeps_the_caret_row_and_drops_the_rest() {
    let mut t = term(20, 6);
    feed(&mut t, "one\r\ntwo\r\nthree\r\nprompt$ ");
    t.clear_screen_and_history();

    assert_eq!(line(&t, 0), "prompt$", "the caret's row did not survive");
    for row in 1..6 {
        assert_eq!(line(&t, row), "", "row {row} was not cleared");
    }
    assert_eq!(t.cursor().1, 0, "the caret did not move to the top");
}

/// And it takes the scrollback with it — that is the whole difference from `clear(1)`,
/// which only scrolls the screen out of sight.
#[test]
fn clearing_drops_the_scrollback_too() {
    let mut t = term(20, 3);
    feed(&mut t, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
    assert!(t.state.screen.scrollback_len() > 0, "nothing scrolled off");
    t.clear_screen_and_history();
    assert_eq!(t.state.screen.scrollback_len(), 0);
}

/// An application owns the alternate screen. Wiping it would leave `vim` drawing into
/// a hole it has no reason to repaint.
#[test]
fn clearing_leaves_the_alternate_screen_alone() {
    let mut t = term(20, 3);
    feed(&mut t, "\x1b[?1049h");
    feed(&mut t, "editor");
    t.clear_screen_and_history();
    assert_eq!(line(&t, 0), "editor");
}

/// The whole `clear(1)` contract: ED 3 drops saved lines, then CUP + ED 2 clears
/// the live display. This used to pin the exact opposite behaviour and let the
/// terminfo-advertised E3 sequence be ignored without a failing regression test.
#[test]
fn clear_sequence_drops_saved_lines_and_clears_the_display() {
    let mut t = term(20, 3);
    feed(&mut t, "a\r\nb\r\nc\r\nd\r\ne\r\nf");
    assert!(t.state.screen.scrollback_len() > 0, "nothing scrolled off");

    // The whole of what `clear(1)` sends.
    feed(&mut t, "\x1b[3J\x1b[H\x1b[2J");
    assert_eq!(t.state.screen.scrollback_len(), 0, "`clear` kept saved lines");
    assert_eq!(line(&t, 0), "", "`clear` left the viewport behind");
    assert_eq!(t.cursor(), (0, 0));
}

/// A `Live` setting: a theme change repaints the text that was following the
/// palette and leaves alone the text that was not.
#[test]
fn a_theme_change_moves_default_text_and_only_default_text() {
    let ember = crate::THEMES
        .iter()
        .find(|t| t.key == "ember")
        .copied()
        .unwrap();
    let mut t = term(10, 2);
    feed(&mut t, "\x1b[31mR\x1b[0mN\x1b[38;2;10;20;30mE");
    t.set_theme(ember);

    assert_eq!(
        t.cell(1, 0).unwrap().fg,
        ember.fg,
        "default-foreground text did not follow the palette"
    );
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        default_theme().ansi()[1],
        "an ANSI-coloured run was repainted"
    );
    assert_eq!(
        t.cell(2, 0).unwrap().fg,
        pack(10, 20, 30),
        "a 38;2 colour was repainted — the design says an exact colour is exact"
    );
}

/// The pen follows the palette by its **bit**, not by a colour comparison. A `38;2`
/// that happens to equal the old theme's foreground is still a colour the program
/// asked for by number, and the design says an exact colour is exact.
#[test]
fn a_pen_holding_an_exact_colour_equal_to_the_old_default_is_not_moved() {
    let ember = crate::THEMES
        .iter()
        .find(|t| t.key == "ember")
        .copied()
        .unwrap();
    let before = default_theme().fg;
    // `0xRRGGBBAA` — the alpha is the *low* byte, so the channels sit at 24/16/8.
    // Reading them from 16/8/0 builds a colour one byte out of phase, and the test
    // then asserts against a value nothing ever wrote.
    let (r, g, b) = (
        (before >> 24) & 0xff,
        (before >> 16) & 0xff,
        (before >> 8) & 0xff,
    );

    let mut t = term(10, 2);
    feed(&mut t, &format!("\x1b[38;2;{r};{g};{b}m"));
    t.set_theme(ember);
    feed(&mut t, "x");

    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        before,
        "an exact colour was repainted because it matched the old default"
    );
}

/// And the other half: a pen that really is on the default has to move with it, or
/// everything typed after a theme change comes out in the old palette.
#[test]
fn a_default_pen_follows_the_palette() {
    let ember = crate::THEMES
        .iter()
        .find(|t| t.key == "ember")
        .copied()
        .unwrap();
    let mut t = term(10, 2);
    t.set_theme(ember);
    feed(&mut t, "x");
    assert_eq!(t.cell(0, 0).unwrap().fg, ember.fg);
}

#[test]
fn a_theme_change_in_the_alternate_screen_reaches_the_parked_primary() {
    let ember = crate::THEMES
        .iter()
        .find(|t| t.key == "ember")
        .copied()
        .unwrap();
    let mut t = term(20, 3);
    feed(&mut t, "primary");
    feed(&mut t, "\x1b[?1049h");

    t.set_theme(ember);
    feed(&mut t, "\x1b[?1049lX");

    assert_eq!(t.cell(0, 0).unwrap().fg, ember.fg);
    assert_eq!(t.cell(7, 0).unwrap().fg, ember.fg);
}

#[test]
fn osc_10_in_the_alternate_screen_reaches_the_parked_primary() {
    let mut t = term(20, 3);
    feed(&mut t, "primary\x1b[?1049h");
    feed(&mut t, "\x1b]10;#123456\x07\x1b[?1049lX");

    assert_eq!(t.cell(0, 0).unwrap().fg, pack(0x12, 0x34, 0x56));
    assert_eq!(t.cell(7, 0).unwrap().fg, pack(0x12, 0x34, 0x56));
}

/// The bit has to survive the trip into history, or a theme change would leave the
/// scrollback on the old palette while the live screen moved.
#[test]
fn scrolled_off_default_text_follows_the_palette_too() {
    let ember = crate::THEMES
        .iter()
        .find(|t| t.key == "ember")
        .copied()
        .unwrap();
    let mut t = term(10, 2);
    feed(&mut t, "old\r\n\r\n\r\n\r\n");
    assert!(t.state.screen.scrollback_len() > 0, "nothing scrolled off");
    t.set_theme(ember);
    t.state
        .screen
        .scroll_view(t.state.screen.scrollback_len() as isize);
    let cell = crate::GridSource::cell(&t.state.screen, 0, 0).expect("the stored line");
    assert_eq!(cell.fg, ember.fg);
}

#[test]
fn truecolor_sgr_is_understood_in_both_forms() {
    let mut t = term(10, 2);
    feed(&mut t, "\x1b[38;2;10;20;30mA");
    assert_eq!(t.cell(0, 0).unwrap().fg, pack(10, 20, 30));

    let mut t2 = term(10, 2);
    feed(&mut t2, "\x1b[38:2::40:50:60mB");
    assert_eq!(t2.cell(0, 0).unwrap().fg, pack(40, 50, 60));
}

#[test]
fn out_of_range_sgr_colours_clamp_instead_of_wrapping() {
    let mut t = term(10, 2);
    feed(&mut t, "\x1b[38;2;999;300;256mX");
    assert_eq!(t.cell(0, 0).unwrap().fg, pack(255, 255, 255));
}

#[test]
fn inverse_video_swaps_and_gives_the_background_a_colour() {
    let mut t = term(10, 2);
    feed(&mut t, "\x1b[7mX");
    let c = t.cell(0, 0).unwrap();
    assert_ne!(
        c.bg & 0xff,
        0,
        "inverse cell must have an opaque background"
    );
    assert_eq!(
        c.bg,
        default_theme().fg,
        "background should be the old foreground"
    );
}

#[test]
fn bold_and_underline_reach_the_cell_flags() {
    let mut t = term(10, 2);
    feed(&mut t, "\x1b[1;4mX");
    let c = t.cell(0, 0).unwrap();
    assert_ne!(c.flags & flags::BOLD, 0);
    assert_ne!(c.flags & flags::UNDERLINE, 0);
}

#[test]
fn save_and_restore_cursor_round_trips() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[3;7H\x1b7\x1b[1;1HX\x1b8Y");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'X');
    assert_eq!(t.cell(6, 2).unwrap().ch, 'Y');
}

#[test]
fn alternate_screen_cursor_does_not_clobber_dec_saved_cursor() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[2;3H\x1b7");
    feed(&mut t, "\x1b[4;5H\x1b[?1049h\x1b[1;1H\x1b7\x1b[?1049l");
    assert_eq!(
        t.cursor(),
        (4, 3),
        "alternate-screen cursor was not restored"
    );
    feed(&mut t, "\x1b8X");
    assert_eq!(t.cell(2, 1).unwrap().ch, 'X', "DECRC save was overwritten");
}

/// The alternate screen must not leak into the primary one, and coming back must
/// restore what was there.
#[test]
fn the_alternate_screen_is_separate_and_restores() {
    let mut t = term(20, 3);
    feed(&mut t, "primary content");
    feed(&mut t, "\x1b[?1049h");
    assert_eq!(line(&t, 0), "", "alternate screen was not blank");
    feed(&mut t, "alt content");
    assert_eq!(line(&t, 0), "alt content");
    feed(&mut t, "\x1b[?1049l");
    assert_eq!(line(&t, 0), "primary content", "primary was not restored");
}

/// Spec §9.7: a redraw in the alternate screen must not scramble the whole screen.
#[test]
fn a_redraw_in_the_alternate_screen_does_not_re_animate_unchanged_cells() {
    let mut t = term(20, 3);
    feed(&mut t, "\x1b[?1049h");
    t.advance(b"\x1b[1;1H-- INSERT --", 1000);
    t.advance(b"\x1b[1;1H-- INSERT --", 5000);
    let c = t.cell(0, 0).unwrap();
    assert_eq!(c.birth_ms, 1000, "an identical redraw re-birthed the cell");
    assert_eq!(c.flags & flags::MORPH, 0);
    assert_eq!(c.flags & flags::MORPH_SHORT, 0);
}

#[test]
fn osc_sets_the_window_title() {
    let mut t = term(20, 3);
    feed(&mut t, "\x1b]0;my title\x07");
    assert_eq!(t.state.title, "my title");
}

/// The inverse of `row_semantic`'s `viewport_line + row`: a caller holding a
/// `SemanticPoint` needs the row its absolute line is showing on.
#[test]
fn viewport_row_inverts_the_absolute_line_mapping() {
    let mut t = term(20, 3);
    t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07echo", 100);
    let block = t.command_blocks().back().expect("a block was started");
    let input = block.input_start.expect("B was not recorded");
    assert_eq!(t.viewport_row(input.line), Some(0));

    // Scrolling the prompt off the top makes its line unreachable rather than
    // wrapping round to some other row.
    t.advance(b"\r\na\r\nb\r\nc\r\nd", 200);
    assert_eq!(t.viewport_row(input.line), None);
    assert_eq!(t.viewport_row(t.cursor_line()), Some(t.cursor().1));
}

#[test]
fn osc_133_tracks_command_boundaries_without_rendering_them() {
    let mut t = term(20, 3);
    t.advance(b"\x1b]133;A\x07", 100);
    t.advance(b"$ \x1b]133;B\x1b\\echo hi\r\n", 110);
    t.advance(b"\x1b]133;C\x07hi\r\n", 200);
    t.advance(b"\x1b]133;D;0\x07", 275);

    assert_eq!(line(&t, 0), "$ echo hi");
    assert_eq!(line(&t, 1), "hi");
    let block = t.command_blocks().back().unwrap();
    assert_eq!(block.prompt_start, SemanticPoint { line: 0, col: 0 });
    assert_eq!(block.input_start, Some(SemanticPoint { line: 0, col: 2 }));
    assert_eq!(block.output_start, Some(SemanticPoint { line: 1, col: 0 }));
    assert_eq!(block.exit_code, Some(0));
    assert_eq!(block.duration_ms(), Some(75));
    assert_eq!(t.semantic_phase(), SemanticPhase::Complete);
    assert_eq!(t.semantic_revision(), 4);
}

#[test]
fn an_idle_prompt_does_not_fill_empty_rows_with_command_semantics() {
    let mut t = term(20, 4);
    t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07", 100);

    for row in 0..4 {
        assert_eq!(t.row_semantic(row), RowSemantic::default());
    }
}

#[test]
fn an_active_command_block_stops_at_the_cursor_line() {
    let mut t = term(20, 4);
    t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07echo", 100);

    assert_ne!(t.row_semantic(0).block, 0);
    for row in 1..4 {
        assert_eq!(t.row_semantic(row), RowSemantic::default());
    }
}

#[test]
fn prompt_semantics_keep_the_exact_marker_column() {
    let mut t = term(20, 3);
    t.advance(b"log \x1b]133;A\x07> \x1b]133;B\x07run\r\n", 100);
    t.advance(b"\x1b]133;C\x07done\r\n\x1b]133;D;0\x07", 200);

    let row = t.row_semantic(0);
    assert_ne!(row.flags & row_flags::PROMPT, 0);
    assert_eq!(row.prompt_col, 4);
}

#[test]
fn osc_133_survives_parser_chunk_boundaries_and_bad_status() {
    let mut t = term(10, 2);
    t.advance(b"\x1b]13", 10);
    t.advance(b"3;A\x1b", 10);
    t.advance(b"\\\x1b]133;D;not-a-number\x07", 20);

    assert_eq!(t.command_blocks().len(), 1);
    assert_eq!(t.command_blocks()[0].exit_code, None);
    assert_eq!(t.cursor(), (0, 0));
    assert_eq!(line(&t, 0), "");
}

#[test]
fn semantic_points_remain_absolute_after_visible_scrolling() {
    let mut t = term(10, 2);
    t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n", 100);
    t.advance(b"\x1b]133;C\x07out\r\n\x1b]133;D;3\x07", 150);

    let block = t.command_blocks().back().unwrap();
    assert_eq!(block.prompt_start.line, 0);
    assert_eq!(block.output_start.unwrap().line, 1);
    assert_eq!(block.finished_at.unwrap().line, 2);
}

#[test]
fn private_modes_toggle_cursor_and_bracketed_paste() {
    let mut t = term(20, 3);
    assert!(t.state.cursor_visible);
    feed(&mut t, "\x1b[?25l");
    assert!(!t.state.cursor_visible);
    feed(&mut t, "\x1b[?25h");
    assert!(t.state.cursor_visible);

    assert!(!t.state.bracketed_paste);
    feed(&mut t, "\x1b[?2004h");
    assert!(t.state.bracketed_paste);
}

/// Inherited `cnorm`/`cvvis` use private mode 12, so terminfo and the renderer must
/// agree on its effect instead of advertising a cursor state transition we ignore.
#[test]
fn private_mode_twelve_controls_cursor_blink() {
    let mut t = term(20, 3);
    assert_eq!(t.state.cursor_blink, None);
    feed(&mut t, "\x1b[?12h");
    assert_eq!(t.state.cursor_blink, Some(true));
    feed(&mut t, "\x1b[?12l");
    assert_eq!(t.state.cursor_blink, Some(false));

    feed(&mut t, "\x1b[?12$p");
    assert_eq!(t.state.reply, b"\x1b[?12;2$y");
}

#[test]
fn private_mode_one_toggles_application_cursor_keys() {
    let mut t = term(20, 3);
    assert!(!t.state.application_cursor);
    feed(&mut t, "\x1b[?1h");
    assert!(t.state.application_cursor);
    feed(&mut t, "\x1b[?1l");
    assert!(!t.state.application_cursor);
}

#[test]
fn tabs_advance_to_eight_column_stops() {
    let mut t = term(40, 2);
    feed(&mut t, "a\tb\tc");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'a');
    assert_eq!(t.cell(8, 0).unwrap().ch, 'b');
    assert_eq!(t.cell(16, 0).unwrap().ch, 'c');
}

#[test]
fn a_scroll_keeps_moved_cells_from_re_animating() {
    // Scrolling moves content; it does not change it. Re-birthing on scroll would
    // make every screenful of output morph twice.
    let mut t = term(10, 3);
    t.advance(b"one\r\ntwo\r\nthree", 1000);
    let before = t.cell(0, 1).unwrap().birth_ms;
    t.advance(b"\r\nfour", 9000);
    // "two" moved from row 1 to row 0.
    assert_eq!(line(&t, 0), "two");
    assert_eq!(
        t.cell(0, 0).unwrap().birth_ms,
        before,
        "a scrolled cell was re-birthed"
    );
}

#[test]
fn resize_clamps_the_cursor_into_the_new_grid() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[5;20H");
    t.resize(10, 2);
    let (c, r) = t.cursor();
    assert!(c < 10 && r < 2, "cursor {c},{r} outside the resized grid");
}

#[test]
fn garbage_bytes_do_not_panic() {
    let mut t = term(20, 5);
    // Truncated sequences, invalid UTF-8, huge parameters.
    t.advance(b"\x1b[", 0);
    t.advance(b"\x1b[999999999;999999999H", 0);
    t.advance(&[0xff, 0xfe, 0x00, 0x1b, b'[', b'?'], 0);
    t.advance(b"\x1b]0;unterminated", 0);
    assert!(t.cursor().0 < 20);
}

#[test]
fn maximum_csi_parameters_saturate_without_overflow() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[65535B\x1b[65535C\x1b[65535X");
    assert_eq!(t.cursor(), (19, 4));
}

#[test]
fn tab_at_the_largest_grid_width_does_not_overflow() {
    let mut t = term(u16::MAX, 1);
    feed(&mut t, "\x1b[65535G\t");
    assert_eq!(t.cursor(), (u16::MAX - 1, 0));
}

// --- RIS / DECSTR ---

#[test]
fn ris_resets_modes_bracketed_paste_and_mouse_tracking() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2004h\x1b[?1000h"); // bracketed paste + mouse tracking on
    assert!(t.state.bracketed_paste);
    assert!(t.state.mouse.buttons);
    feed(&mut t, "\x1bc"); // RIS
    assert!(!t.state.bracketed_paste);
    assert!(!t.state.mouse.buttons);
}

/// A stale DECSC save surviving RIS would let a later `ESC 8` resurrect the exact
/// cursor position (and SGR state) `reset` was supposed to leave behind.
#[test]
fn ris_clears_the_saved_dec_cursor_too() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[5;5H\x1b7"); // move, then DECSC-save that position
    feed(&mut t, "\x1bc"); // RIS
    feed(&mut t, "\x1b8"); // DECRC: must land on the post-reset home, not (4, 4)
    assert_eq!(t.cursor(), (0, 0), "ESC 8 after RIS restored a pre-reset cursor");
}

#[test]
fn decstr_soft_resets_modes_without_clearing_the_screen() {
    let mut t = term(20, 5);
    feed(&mut t, "hello\x1b[?1000h");
    feed(&mut t, "\x1b[!p"); // DECSTR
    assert!(!t.state.mouse.buttons);
    assert_eq!(
        t.cell(0, 0).unwrap().ch,
        'h',
        "DECSTR must not clear screen content"
    );
}

// --- REP ---

#[test]
fn rep_repeats_the_last_printed_character() {
    let mut t = term(20, 5);
    feed(&mut t, "x\x1b[4b"); // print 'x', then repeat it 4 more times
    for col in 0..5 {
        assert_eq!(t.cell(col, 0).unwrap().ch, 'x', "col {col}");
    }
}

#[test]
fn rep_with_no_prior_character_is_a_no_op() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[4b");
    // An untouched cell reports `None` (`GridSource::cell`'s "nothing here" case),
    // not `Some` of a blank — `.unwrap()` would panic on a no-op exactly as it
    // would on a real one, so this reads it the same way `line()` above does.
    assert_eq!(t.cell(0, 0).map_or(' ', |c| c.ch), ' ');
}

/// `last_printed` is not cleared by a cursor move or any other control byte in
/// between — matching real xterm, where `x`, then move, then `REP` still repeats
/// `x`. Locks in the corrected doc comment on the `'b'` arm.
#[test]
fn rep_survives_a_cursor_move_in_between() {
    let mut t = term(20, 5);
    feed(&mut t, "x\x1b[3;3H\x1b[2b"); // print 'x', move away, then REP twice
    assert_eq!(t.cell(2, 2).unwrap().ch, 'x', "col 2");
    assert_eq!(t.cell(3, 2).unwrap().ch, 'x', "col 3");
}

// --- Tab stops ---

/// An `HTS` stop is reachable, and — the half that used to be wrong (defect D2-a) —
/// it does **not** jump the queue past a default stop standing in front of it. Before
/// the dense table this asserted `9`, the custom stop, because an explicit stop
/// outranked every implicit one; all three oracles stop at the default 8 first.
#[test]
fn a_default_stop_in_front_outranks_a_custom_one_behind_it() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[10G\x1bH"); // move to col 10 (1-based) = 0-based 9, set a stop
    feed(&mut t, "\x1b[5G\x1b[I"); // move to 0-based 4, CHT (forward tab) once
    assert_eq!(t.state.col, 8, "the default stop at 0-based 8 comes first");
    feed(&mut t, "\x1b[I"); // one more, from the default stop
    assert_eq!(t.state.col, 9, "and the custom stop at 0-based 9 is the next one");
}

/// A single `HTS` adds one stop; it must not disturb the every-8 grid everywhere
/// else the way `TBC 3` does — plain `Tab` past the custom stop still has to land on
/// the next multiple of 8, not the right margin.
#[test]
fn hts_does_not_erase_the_default_grid_elsewhere() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[5G\x1bH"); // HTS at col 5 (1-based) = 0-based index 4
    feed(&mut t, "\x1b[11G\t"); // col 11 (1-based) = index 10, plain Tab
    assert_eq!(t.state.col, 16, "the default grid must still apply past the HTS stop");
}

/// `TBC 0` clears the stop under the cursor whoever put it there. Both halves matter:
/// a custom stop clears (this test's first leg) **and** a default one does (the
/// second) — the second is defect D3-a, which the sparse table could not express
/// because a default stop was never in the list `TBC 0` filtered.
#[test]
fn tbc_clears_the_stop_at_the_cursor_custom_or_default() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[10G\x1bH\x1b[0g"); // set a stop at 0-based 9, then clear it
    feed(&mut t, "\x1b[5G\x1b[I");
    assert_eq!(t.state.col, 8, "the cleared custom stop is gone; the default at 8 stands");

    let mut t = term(40, 5);
    feed(&mut t, "\x1b[9G\x1b[0g"); // sit on the *default* stop at 0-based 8 and clear it
    feed(&mut t, "\x1b[1G\x1b[I");
    assert_eq!(t.state.col, 16, "a cleared default stop is gone too — tab on to 16");
}

/// `TBC 3` — unlike `TBC 0` above — clears every column at once, the power-on grid
/// included, leaving a tab nowhere to go but the right margin.
#[test]
fn tbc_3_clears_every_stop_including_the_default_grid() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[3g"); // TBC Ps=3: clear every stop, no HTS ever run
    feed(&mut t, "\x1b[5G\x1b[I"); // col 5 (1-based) = index 4, CHT once
    assert_eq!(t.state.col, 39, "TBC 3 must leave no stops — straight to the right margin");
}

#[test]
fn cbt_without_a_custom_stop_uses_the_default_grid_backwards() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[20G\x1b[Z"); // col 20 (1-based) = 0-based 19; back-tab once
    assert_eq!(t.state.col, 16, "0-based col 16 is the default stop below 19");
}

/// The stop table is per-column, so a resize has to reshape it — and this pins *how*,
/// because the choice is ours rather than an oracle's: a program's own stops survive
/// inside the columns that survive, and columns that appear arrive with the power-on
/// grid on them. Ghostty discards every custom stop on a width change instead.
#[test]
fn a_resize_keeps_the_custom_stops_inside_the_surviving_columns() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[4G\x1bH"); // custom stop at 0-based 3
    t.resize(40, 5);
    feed(&mut t, "\x1b[1G\t");
    assert_eq!(t.state.col, 3, "the custom stop survived the widening");
    feed(&mut t, "\x1b[17G\t"); // 0-based 16, tabbing into columns that did not exist before
    assert_eq!(t.state.col, 24, "the grown region arrived carrying the default grid");
    t.resize(20, 5);
    feed(&mut t, "\x1b[1G\t");
    assert_eq!(t.state.col, 3, "and it is still there after shrinking back");
}

// --- SCS / SO-SI (DEC special graphics charset) ---

/// The common real-world idiom (`xterm-256color`'s `smacs=\E(0`/`rmacs=\E(B`, the
/// terminfo this app's own `TERM=xterm-metalterm` inherits `use=`s): GL is G0 already at
/// power-on, so redesignating G0 alone — no `SO`/`SI` at all — must switch drawing
/// immediately.
#[test]
fn g0_dec_graphics_translates_immediately_with_no_shift_out() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b(0"); // SCS G0 = DEC special graphics
    feed(&mut t, "q"); // 'q' in DEC special graphics is a horizontal line
    assert_eq!(
        t.cell(0, 0).unwrap().ch,
        '\u{2500}',
        "ESC(0 alone must draw a line — no SO needed, GL is G0 by default"
    );
    feed(&mut t, "\x1b(B"); // SCS G0 back to ASCII
    feed(&mut t, "q");
    assert_eq!(t.cell(1, 0).unwrap().ch, 'q', "ESC(B must restore literal ASCII");
}

/// The `screen`/`tmux` idiom (`enacs=\E(B\E)0`, `smacs=^N`, `rmacs=^O`): G0 stays
/// ASCII throughout, G1 is the one designated DEC-graphics, and `SO`/`SI` pick
/// which of the two GL currently points at.
#[test]
fn so_si_switch_between_g0_and_a_separately_designated_g1() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b(B\x1b)0"); // enacs: G0 = ASCII, G1 = DEC special graphics
    feed(&mut t, "\x0e"); // SO: shift GL onto G1
    feed(&mut t, "q");
    feed(&mut t, "\x0f"); // SI: shift GL back onto G0
    feed(&mut t, "q");
    assert_eq!(
        t.cell(0, 0).unwrap().ch,
        '\u{2500}',
        "SO must invoke G1, which enacs designated DEC special graphics"
    );
    assert_eq!(t.cell(1, 0).unwrap().ch, 'q', "SI must invoke G0, which is still ASCII");
}

/// Beyond the horizontal line: the corner and tee glyphs tmux/vim box-drawing
/// actually leans on, so the table isn't a one-character demo that happens to work.
/// Uses the G0-only idiom (no `SO`) since that's the one that needs no shift.
#[test]
fn dec_special_graphics_covers_the_box_drawing_set() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b(0lkmjtuvwn");
    for (col, ch) in "┌┐└┘├┤┴┬┼".chars().enumerate() {
        assert_eq!(t.cell(col as u16, 0).unwrap().ch, ch, "col {col}");
    }
}

// --- OSC 4/10/11/12 ---

#[test]
fn osc_11_query_replies_with_the_current_background_colour() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]11;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert!(reply.starts_with("\x1b]11;rgb:"), "got {reply:?}");
}

/// **A query never lies about what a set did** — the property this test has always been
/// about, with the answer the other way round since R3-10 (decision D-02).
///
/// It read `osc_11_set_is_refused_so_a_later_query_does_not_lie` and asserted
/// `t.state.theme.bg == before`, on the argument that OSC 11's set has nowhere real to land
/// because the window background is the renderer's own clear colour. The set now lands in the
/// model — every engine measured accepts it, and refusing while still answering a query is
/// the same lie from the other side. What must not happen is the two disagreeing, so this
/// asserts the *round trip*: what a query reports is what the set stored. The renderer
/// remains free to composite that colour under a material rather than paint it literally.
///
/// OSC 12 is here too, because its slot (`cursor_colour`) is new and starts empty: the query
/// has to answer the renderer's default before a program asks, and the program's colour
/// after — which is also the control that this test is not simply reading back a constant.
#[test]
fn an_osc_colour_query_reports_what_the_set_stored() {
    let mut t = term(20, 5);
    let before = t.state.theme.bg;
    feed(&mut t, "\x1b]11;#123456\x07");
    assert_ne!(t.state.theme.bg, before, "OSC 11 must accept a set");
    assert_eq!(t.state.theme.bg, pack(0x12, 0x34, 0x56), "and store the colour it was given");
    t.state.reply.clear();
    feed(&mut t, "\x1b]11;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(
        // Four digits a component: `format_colour_reply` answers in xterm's 16-bit form.
        reply, "\x1b]11;rgb:1212/3434/5656\x07",
        "the query must report the colour the set stored, not the one it replaced"
    );

    // OSC 12: `None` first, so the reply is the renderer's default, then the program's own.
    assert_eq!(t.state.cursor_colour, None, "no program has asked yet");
    let default_reply = {
        t.state.reply.clear();
        feed(&mut t, "\x1b]12;?\x07");
        String::from_utf8(t.state.reply.clone()).unwrap()
    };
    feed(&mut t, "\x1b]12;#abcdef\x07");
    assert_eq!(t.state.cursor_colour, Some(pack(0xab, 0xcd, 0xef)), "OSC 12 must accept a set");
    t.state.reply.clear();
    feed(&mut t, "\x1b]12;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1b]12;rgb:abab/cdcd/efef\x07", "and the query must report it");
    assert_ne!(reply, default_reply, "the reply moved — the reader is not stuck on a constant");
}

#[test]
fn osc_4_sets_a_palette_entry() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]4;1;#ff0000\x07");
    feed(&mut t, "\x1b[31mX"); // SGR 31 = palette index 1 (red)
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        pack(0xff, 0x00, 0x00),
        "palette index 1 must now resolve to the OSC 4 colour"
    );
}

/// `\e[31m` and `\e[38;5;1m` name the same ANSI slot two different ways — an
/// `OSC 4` customization has to reach both, or a program that happens to use the
/// extended form draws the old colour forever.
#[test]
fn osc_4_customization_reaches_sgr_38_5_n_too() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]4;1;#ff0000\x07");
    feed(&mut t, "\x1b[38;5;1mX");
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        pack(0xff, 0x00, 0x00),
        "38;5;1 must resolve through the same OSC-4-customized table as SGR 31"
    );
}

#[test]
fn osc_10_sets_and_then_queries_the_default_foreground() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]10;#112233\x07");
    assert_eq!(t.state.theme.fg, pack(0x11, 0x22, 0x33));
    feed(&mut t, "\x1b]10;?\x07");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1b]10;rgb:1111/2222/3333\x07");
}

/// A reply is ST-terminated when the query was — `format_colour_reply` must not
/// hard-code `BEL`, or a program that sent `ST` (as base16-shell and friends do)
/// gets an answer it may not parse.
#[test]
fn osc_query_reply_echoes_the_terminator_the_query_used() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]11;?\x1b\\"); // ST-terminated query
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert!(reply.ends_with("\x1b\\"), "got {reply:?}");
    assert!(!reply.contains('\x07'), "got {reply:?}");
}

/// **J9 — `OSC 9` and `OSC 777 ; notify`.** The core parses and surfaces; the shell
/// posts. The witness is the parsed event, never a real banner.
///
/// The control is the first assertion and the last: a reader that cannot say **no
/// event** witnesses nothing (METHOD §6), so the slot is checked empty before, and
/// checked empty again after a sequence that must not produce one.
#[test]
fn osc_9_and_777_surface_a_notification_the_shell_can_post() {
    let mut t = term(20, 5);
    assert_eq!(t.state.notification, None, "nothing has asked yet");

    feed(&mut t, "\x1b]9;the build finished\x07");
    assert_eq!(
        t.state.notification.take(),
        Some(Notification { title: String::new(), body: "the build finished".into() }),
        "OSC 9 carries a body and no title"
    );
    assert_eq!(t.state.notification, None, "the slot is taken, not left filled");

    feed(&mut t, "\x1b]777;notify;mt;the build finished\x1b\\");
    assert_eq!(
        t.state.notification.take(),
        Some(Notification { title: "mt".into(), body: "the build finished".into() }),
        "OSC 777 carries both"
    );
}

/// **`OSC 9 ; 4` is ConEmu progress, not a notification.** A terminal that does not
/// separate the two hands the user a banner reading `4;50` every time a program
/// reports a percentage. rio tests for the progress form first and falls back; so do
/// we, and the reading is what the slot stays empty for.
#[test]
fn osc_9_progress_reports_do_not_become_notifications() {
    let mut t = term(20, 5);
    for sequence in ["\x1b]9;4;1;50\x07", "\x1b]9;4;0;0\x07", "\x1b]9\x07", "\x1b]777;notify\x07"] {
        feed(&mut t, sequence);
        assert_eq!(t.state.notification, None, "{sequence:?} must not raise a notification");
    }
    // The control: the arm is reached and does fire for a real one.
    feed(&mut t, "\x1b]9;real\x07");
    assert!(t.state.notification.is_some(), "the reader is stuck at `no event`");
}

/// **I14 — the three size reports answer from real state.** The consistency check is
/// the one that catches the whole class of error at once: `14 t` divided by `18 t`
/// must equal `16 t`, which it can only do if the pixel answer is the *text area* and
/// not the padded drawable. Ghostty's own numbers pass the same check
/// (14 x 40 = 560, 42 x 18 = 756).
#[test]
fn csi_t_size_reports_are_internally_consistent() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    feed(&mut t, "\x1b[14t");
    assert_eq!(reply(&mut t), "\x1b[4;560;756t", "14 t: the text area in pixels");
    feed(&mut t, "\x1b[16t");
    assert_eq!(reply(&mut t), "\x1b[6;40;18t", "16 t: one cell in pixels");
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;14;42t", "18 t: the text area in cells");
}

/// The reports follow the state rather than a constant — a resize and a font change
/// each move them, which is what "answer from real state" has to mean.
#[test]
fn csi_t_size_reports_follow_a_resize_and_a_font_change() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;14;42t");
    t.resize(80, 24);
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;24;80t", "18 t must follow the grid");
    feed(&mut t, "\x1b[14t");
    assert_eq!(reply(&mut t), "\x1b[4;960;1440t", "14 t must follow it too");
    t.state.set_cell_size(20, 44);
    feed(&mut t, "\x1b[16t");
    assert_eq!(reply(&mut t), "\x1b[6;44;20t", "16 t must follow the cell metrics");
}

/// A model with no window answers zero rather than staying silent: a program that
/// queries and waits for an answer hangs, which is defect `J2-a`'s lesson one row
/// over. `18 t` is always answerable — the grid exists with or without pixels.
#[test]
fn csi_t_answers_before_the_shell_has_reported_any_pixels() {
    let mut t = term(42, 14);
    feed(&mut t, "\x1b[14t");
    assert_eq!(reply(&mut t), "\x1b[4;0;0t", "unknown pixels are zero, not silence");
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;14;42t", "the cell answer needs no pixels");
}

/// **`CSI 21 t` — the title query — is refused, and that is a security decision.**
/// Reading the title back turns whatever the shell put there (cwd, branch, the
/// running command) into an exfiltration channel for any program that can write to
/// the tty, which is `REMEDIATION` §1.6 Group 1's reasoning for `OSC 52` reads.
/// Ghostty, probed on this machine, answers nothing to it either.
///
/// A report op carrying extra parameters is dropped, which is Ghostty's arity rule.
#[test]
fn csi_t_refuses_the_title_query_and_every_op_it_does_not_implement() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    for sequence in ["\x1b[21t", "\x1b[19t", "\x1b[1t", "\x1b[14;1t", "\x1b[18;2t", "\x1b[t"] {
        feed(&mut t, sequence);
        assert_eq!(reply(&mut t), "", "{sequence:?} must be silent");
    }
    // The control: the arm is reached at all, and answers when it should.
    feed(&mut t, "\x1b[18t");
    assert_eq!(reply(&mut t), "\x1b[8;14;42t");
}

/// **I15 — the title stack.** Push, change, pop; and popping an empty stack keeps the
/// title the terminal has rather than clearing it.
#[test]
fn csi_t_pushes_and_pops_the_window_title() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]0;first\x07");
    feed(&mut t, "\x1b[22;0t");
    feed(&mut t, "\x1b]0;second\x07");
    assert_eq!(t.state.title, "second");
    feed(&mut t, "\x1b[23;0t");
    assert_eq!(t.state.title, "first", "23 t restores the parked title");
    feed(&mut t, "\x1b[23;0t");
    assert_eq!(t.state.title, "first", "an empty stack pops to a no-op, not to a clear");
}

/// The sub-parameter is not decoration: `1` is the *icon* title, which this terminal
/// does not have, so `22;1t` must park nothing — Ghostty's rule
/// (`qwertty-term-vt-0.4.0/src/stream.rs:1551`). Bare `22 t` takes the parameter
/// default of 0 and pushes, which is rio's reading and this file's own convention.
#[test]
fn csi_t_title_stack_reads_the_sub_parameter() {
    for (sequence, parked) in [("\x1b[22;1t", false), ("\x1b[22;2t", true), ("\x1b[22t", true)] {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b]0;first\x07");
        feed(&mut t, sequence);
        feed(&mut t, "\x1b]0;second\x07");
        feed(&mut t, "\x1b[23;0t");
        let restored = t.state.title == "first";
        assert_eq!(restored, parked, "{sequence:?} parked the title: {restored}, wanted {parked}");
    }
}

/// The stack is bounded, and overflow drops the **oldest** — rio's policy. The one
/// that matters is that the most recent push is still the next pop.
#[test]
fn the_title_stack_is_bounded_and_drops_the_oldest() {
    let mut t = term(20, 5);
    for i in 0..TITLE_STACK_MAX_DEPTH + 10 {
        feed(&mut t, &format!("\x1b]0;t{i}\x07"));
        feed(&mut t, "\x1b[22;0t");
    }
    assert_eq!(t.state.title_stack.len(), TITLE_STACK_MAX_DEPTH, "the cap holds");
    feed(&mut t, "\x1b[23;0t");
    assert_eq!(
        t.state.title,
        format!("t{}", TITLE_STACK_MAX_DEPTH + 9),
        "the newest push must survive the overflow"
    );
    assert_eq!(t.state.title_stack[0], format!("t{}", 10), "the oldest ten were dropped");
}

/// RIS clears the parked titles, as rio's full reset does; DECSTR deliberately does
/// not — a program unsticking a mode has not asked to lose them.
#[test]
fn ris_clears_the_title_stack_and_decstr_does_not() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]0;first\x07\x1b[22;0t\x1b]0;second\x07");
    feed(&mut t, "\x1b[!p");
    assert_eq!(t.state.title_stack.len(), 1, "DECSTR keeps the parked titles");
    feed(&mut t, "\x1bc");
    assert!(t.state.title_stack.is_empty(), "RIS clears them");
}

/// **H12 — `?2048`, in-band size reports.** Setting the mode emits one report at
/// once, measured off Ghostty rather than assumed; clearing it is silent; and while
/// the mode is off `in_band_size_report` writes nothing, which is the control that
/// makes the other two readings mean something.
#[test]
fn mode_2048_reports_on_the_set_and_on_demand_afterwards() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    let mut out = Vec::new();
    assert!(!t.state.in_band_size_report(&mut out), "no program has asked yet");
    assert!(out.is_empty(), "nothing may go out unasked");

    feed(&mut t, "\x1b[?2048h");
    assert_eq!(reply(&mut t), "\x1b[48;14;42;560;756t", "the set emits one report at once");
    assert!(t.state.in_band_size_report(&mut out), "the mode is on");
    assert_eq!(String::from_utf8(out.clone()).unwrap(), "\x1b[48;14;42;560;756t");

    t.resize(80, 24);
    out.clear();
    assert!(t.state.in_band_size_report(&mut out));
    assert_eq!(
        String::from_utf8(out.clone()).unwrap(),
        "\x1b[48;24;80;960;1440t",
        "the report follows the grid"
    );

    feed(&mut t, "\x1b[?2048l");
    assert_eq!(reply(&mut t), "", "clearing the mode is silent");
    out.clear();
    assert!(!t.state.in_band_size_report(&mut out), "and stops the reports");
    assert!(out.is_empty());
}

/// DECRQM answers `?2048` off the same field the `h`/`l` arm writes, and both resets
/// clear the mode without clearing the renderer's cell metrics.
#[test]
fn decrqm_reports_in_band_size_reports_and_the_resets_clear_it() {
    let mut t = term(42, 14);
    t.state.set_cell_size(18, 40);
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "reset until a program asks");
    feed(&mut t, "\x1b[?2048h");
    let _ = reply(&mut t);
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(reply(&mut t), "\x1b[?2048;1$y");
    feed(&mut t, "\x1b[!p");
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "DECSTR clears it");
    feed(&mut t, "\x1b[?2048h");
    let _ = reply(&mut t);
    feed(&mut t, "\x1bc");
    feed(&mut t, "\x1b[?2048$p");
    assert_eq!(reply(&mut t), "\x1b[?2048;2$y", "RIS clears it");
    // The metrics are the renderer's measurement, not the program's mode.
    feed(&mut t, "\x1b[16t");
    assert_eq!(reply(&mut t), "\x1b[6;40;18t", "a reset must not forget the cell size");
}

/// **J8 — `OSC 104`.** Bare resets the whole palette, an index list resets only the
/// indices named. Read through a painted cell rather than through the query, so the
/// test witnesses the value `apply_sgr` actually reaches and not just the reply.
#[test]
fn osc_104_resets_the_palette_whole_or_by_index() {
    let mut t = term(20, 5);
    let stock_1 = default_theme().ansi()[1];
    let stock_2 = default_theme().ansi()[2];
    feed(&mut t, "\x1b]4;1;#ff0000;2;#00ff00\x07");
    feed(&mut t, "\x1b]104;2\x07");
    feed(&mut t, "\x1b[31mR\x1b[32mG");
    assert_eq!(t.cell(0, 0).unwrap().fg, pack(0xff, 0x00, 0x00), "104;2 must leave index 1 set");
    assert_eq!(t.cell(1, 0).unwrap().fg, stock_2, "104;2 must restore index 2");
    feed(&mut t, "\x1b]104\x07");
    feed(&mut t, "\x1b[H\x1b[31mR");
    assert_eq!(t.cell(0, 0).unwrap().fg, stock_1, "bare 104 must restore the whole palette");
}

/// **J8 — `OSC 110`/`111`/`112`.** Each restores exactly the slot its set wrote, and
/// `112` restores it to `None` — "no program has asked" — rather than to a colour.
#[test]
fn osc_110_111_112_restore_the_defaults_their_sets_overwrote() {
    let mut t = term(20, 5);
    let (fg, bg) = (default_theme().fg, default_theme().bg);
    feed(&mut t, "\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07");
    assert_eq!(t.state.theme.fg, pack(0x11, 0x22, 0x33));
    feed(&mut t, "\x1b]110\x07");
    assert_eq!(t.state.theme.fg, fg, "110 restores the theme's own foreground");
    assert_eq!(t.state.theme.bg, pack(0x44, 0x55, 0x66), "110 must not touch the background");
    feed(&mut t, "\x1b]111\x07");
    assert_eq!(t.state.theme.bg, bg, "111 restores the theme's own background");
    assert_eq!(t.state.cursor_colour, Some(pack(0x77, 0x88, 0x99)), "111 must not touch the cursor");
    feed(&mut t, "\x1b]112\x07");
    assert_eq!(t.state.cursor_colour, None, "112 returns the slot to `None`, not to a colour");
}

/// The repaint half `OSC 10`'s set already owes: cells hold resolved colours, so a
/// cell painted under the *overridden* default has to follow the reset back.
#[test]
fn osc_110_retints_the_cells_that_followed_the_overridden_default() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]10;#112233\x07");
    feed(&mut t, "A");
    assert_eq!(t.cell(0, 0).unwrap().fg, pack(0x11, 0x22, 0x33));
    feed(&mut t, "\x1b]110\x07");
    assert_eq!(t.cell(0, 0).unwrap().fg, default_theme().fg, "the cell must follow the reset");
}

/// A user theme switch moves the reset targets with it, or `OSC 110` would return to
/// the palette the user left rather than the one they are looking at.
#[test]
fn a_theme_switch_moves_what_osc_110_restores() {
    let mut t = term(20, 5);
    let other = crate::THEMES.iter().find(|th| th.fg != default_theme().fg).copied().unwrap();
    feed(&mut t, "\x1b]10;#112233\x07");
    t.set_theme(other);
    feed(&mut t, "\x1b]10;#445566\x07\x1b]110\x07");
    assert_eq!(t.state.theme.fg, other.fg, "110 must restore the theme in force now");
}

/// **RIS restores the dynamic colours, and did not before `R7-02e`.** A program that
/// set `OSC 11` and died holding it left every later program on a background the
/// user never chose, and `reset` could not undo it. wezterm restores all three.
#[test]
fn ris_restores_the_dynamic_colours_as_well_as_the_palette() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]10;#112233\x07\x1b]11;#445566\x07\x1b]12;#778899\x07");
    feed(&mut t, "\x1bc");
    assert_eq!(t.state.theme.fg, default_theme().fg, "RIS restores the foreground");
    assert_eq!(t.state.theme.bg, default_theme().bg, "RIS restores the background");
    assert_eq!(t.state.cursor_colour, None, "RIS restores the cursor colour");
}

/// base16-shell and similar palette scripts set the whole 16-colour table in one
/// `OSC 4 ; i0 ; spec0 ; i1 ; spec1 ; …` sequence — every pair after the first must
/// land, not just the leading one.
#[test]
fn osc_4_sets_multiple_palette_entries_in_one_sequence() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]4;1;#ff0000;2;#00ff00\x07");
    feed(&mut t, "\x1b[31mR\x1b[32mG");
    assert_eq!(t.cell(0, 0).unwrap().fg, pack(0xff, 0x00, 0x00), "index 1");
    assert_eq!(t.cell(1, 0).unwrap().fg, pack(0x00, 0xff, 0x00), "index 2");
}

// --- bare ?47 ---

#[test]
fn bare_47_enters_and_restores_the_primary_buffer() {
    let mut t = term(20, 5);
    feed(&mut t, "hello");
    feed(&mut t, "\x1b[?47h");
    assert!(t.state.alternate_active(), "?47 alone must enter the alt screen");
    feed(&mut t, "\x1b[?47l");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'h', "leaving ?47 must restore the primary screen");
}

#[test]
fn bare_47_does_not_apply_1049_cursor_restore_semantics() {
    let mut t = term(20, 5);
    feed(&mut t, "primary\x1b[3;4H\x1b[?47h\x1b[2;7H\x1b[?47lX");
    assert_eq!(
        t.cell(6, 1).unwrap().ch,
        'X',
        "47 is only a buffer switch; the alternate cursor remains active"
    );
}

#[test]
fn bare_47_preserves_its_alternate_buffer_but_1047_clears_it_on_exit() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?47hlegacy\x1b[?47l\x1b[?47h");
    assert_eq!(line(&t, 0), "legacy", "47 discarded its persistent buffer");

    feed(&mut t, "\x1b[?1047l\x1b[?47h");
    assert_eq!(line(&t, 0), "", "1047 reset did not clear the alternate buffer");
}

#[test]
fn mode_1049_clears_a_legacy_alternate_buffer_on_entry() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?47hlegacy\x1b[?47l\x1b[?1049h");
    assert_eq!(line(&t, 0), "", "1049 reused uncleared legacy alternate content");
}

#[test]
fn mode_1049_restores_cursor_and_rendition() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31m\x1b[3;4H\x1b[?1049h\x1b[32m\x1b[2;7H\x1b[?1049lX");
    let cell = t.cell(3, 2).expect("1049 did not restore the primary cursor");
    assert_eq!(cell.ch, 'X');
    assert_eq!(cell.fg, t.state.ansi[1], "1049 did not restore the saved SGR pen");
}

// --- DECRQM ---

#[test]
fn decrqm_reports_a_mode_we_own_as_set_or_reset() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2004h");
    feed(&mut t, "\x1b[?2004$p");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1b[?2004;1$y");
}

#[test]
fn decrqm_reports_an_unrecognised_mode_as_zero() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?9999$p");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1b[?9999;0$y");
}

// --- XTVERSION (bonus, not one of the tracked 9 sub-items) ---

#[test]
fn xtversion_replies_with_a_dcs_version_string() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>q");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert!(reply.starts_with("\x1bP>|Metalterm "), "got {reply:?}");
    assert!(reply.ends_with("\x1b\\"), "got {reply:?}");
}

// --- DCS: XTGETTCAP ---

/// The whole point of XTGETTCAP: a program asks for a capability by hex-encoded name
/// and gets the value back, hex-encoded, without a terminfo database in the picture.
/// `436f` is `Co`, `323536` is `256`.
#[test]
fn xtgettcap_answers_the_colour_count() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q436f\x1b\\");
    assert_eq!(t.state.reply, b"\x1bP1+r436f=323536\x1b\\");
}

/// `Co` is the termcap spelling and `colors` the terminfo one. A terminal that
/// answers only one of them refuses half its callers for no reason.
#[test]
fn xtgettcap_answers_both_spellings_of_the_colour_count() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q636f6c6f7273\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1+r636f6c6f7273=323536\x1b\\");
}

/// `RGB` is what a program reads to decide whether to emit truecolor at all, and the
/// value must agree with the `RGB#8` the shipped terminfo entry declares — a terminal
/// that contradicts its own entry is worse than one that says nothing.
#[test]
fn xtgettcap_answers_rgb_with_the_value_the_terminfo_entry_declares() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q524742\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1+r524742=38\x1b\\");
}

/// `TN` is the most-asked capability and is refused on purpose: the honest answer is
/// the `TERM` the child was actually given, which `pty::prepare_terminfo` decides and
/// the model cannot see. A refusal sends the program to `$TERM`, which is right; a
/// guess would send it to a terminfo entry that may not exist on the machine.
#[test]
fn xtgettcap_refuses_the_terminal_name_rather_than_guessing_it() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q544e\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP0+r544e\x1b\\");
}

/// A key capability has to come from a termcap table this terminal does not ship, so
/// it is refused rather than invented. The refusal echoes the name, which is how the
/// requester knows *which* of several queries failed.
#[test]
fn xtgettcap_refuses_a_capability_it_does_not_have() {
    let mut t = term(20, 5);
    // `6b444348` is `kDCH`, a key capability.
    feed(&mut t, "\x1bP+q6b444348\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP0+r6b444348\x1b\\");
}

/// Several names arrive in one request separated by `;`, and the status digit belongs
/// to the whole string — so a mixed request can only be answered honestly as one
/// reply per name. This is the test that pins that decision.
#[test]
fn xtgettcap_answers_each_name_of_a_multi_name_request_separately() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q436f;544e;524742\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(
        reply,
        "\x1bP1+r436f=323536\x1b\\\x1bP0+r544e\x1b\\\x1bP1+r524742=38\x1b\\"
    );
}

/// A name that is not even-length hex cannot be read, so there is nothing safe to
/// echo — the raw bytes could include controls that would corrupt the reply's own
/// framing. The bare refusal is xterm's documented form for an invalid request, and
/// it is still an answer: the program does not sit waiting.
#[test]
fn xtgettcap_refuses_a_malformed_name_without_echoing_it() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q4zz\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP0+r\x1b\\");
}

/// A DCS payload arrives byte by byte and a pty read can split it anywhere. This is
/// the reason the accumulator lives on `TermState` and not on the per-call
/// `Performer` — split the same query across three reads and the answer must not
/// change.
#[test]
fn xtgettcap_survives_a_payload_split_across_reads() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q43");
    assert!(t.state.reply.is_empty(), "must not answer mid-payload");
    feed(&mut t, "6f");
    feed(&mut t, "\x1b\\");
    assert_eq!(t.state.reply, b"\x1bP1+r436f=323536\x1b\\");
}

// --- DCS: bounding the payload ---

/// An unterminated DCS is a memory-exhaustion path: `put` is called for every byte
/// the program ever writes. Past the cap the sequence is abandoned rather than
/// truncated — answering a truncated name would mean answering a question nobody
/// asked — and, critically, the next well-formed query still works.
#[test]
fn an_oversized_dcs_payload_is_abandoned_and_does_not_wedge_the_next_query() {
    let mut t = term(20, 5);
    let flood = "41".repeat(DCS_PAYLOAD_LIMIT); // twice the cap, unterminated
    feed(&mut t, &format!("\x1bP+q{flood}"));
    assert!(
        t.state.dcs_payload.len() <= DCS_PAYLOAD_LIMIT,
        "payload grew past the cap: {}",
        t.state.dcs_payload.len()
    );
    feed(&mut t, "\x1b\\");
    assert!(
        t.state.reply.is_empty(),
        "an overrun request must not be answered: {:?}",
        t.state.reply
    );
    feed(&mut t, "\x1bP+q436f\x1b\\");
    assert_eq!(t.state.reply, b"\x1bP1+r436f=323536\x1b\\");
}

/// A DCS abandoned without a terminator never reaches `unhook`, so the buffer is
/// cleared when the *next* one opens. Without that, the leftover bytes prepend
/// themselves onto the next request and it is answered as a different question.
#[test]
fn an_abandoned_dcs_does_not_leak_its_payload_into_the_next_one() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q4341"); // `CA`, never terminated
    feed(&mut t, "\x1bP+q436f\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert!(
        reply.ends_with("\x1bP1+r436f=323536\x1b\\"),
        "the second query must be answered on its own bytes: {reply:?}"
    );
}

// --- DCS: DECRQSS ---

/// DECSTBM is one-based on the wire and zero-based in the model. Report it off by one
/// and a program that saves and restores the scroll region walks it up the screen.
#[test]
fn decrqss_reports_the_scroll_region() {
    let mut t = term(20, 10);
    feed(&mut t, "\x1b[2;7r");
    feed(&mut t, "\x1bP$qr\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r2;7r\x1b\\");
}

/// A default pen reports as a bare `0`: the leading reset has already said that the
/// foreground and background follow the palette, so spelling `39;49` would only add
/// noise.
#[test]
fn decrqss_reports_a_default_pen_as_a_bare_reset() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP$qm\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r0m\x1b\\");
}

/// Every attribute reported has a matching arm in `apply_sgr`, so handing the report
/// back reproduces the pen. Inverse is in here deliberately: it is a separate `Pen`
/// field rather than an attribute bit, which is exactly how it gets forgotten.
#[test]
fn decrqss_reports_the_attributes_that_are_set() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[1;3;7;9;53m");
    feed(&mut t, "\x1bP$qm\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r0;1;3;7;9;53m\x1b\\");
}

/// A styled underline has to come back in the `4:n` sub-parameter form it was set
/// with — reported as a plain `4`, a restore silently flattens a curly underline into
/// a straight one.
#[test]
fn decrqss_reports_a_styled_underline_in_its_sub_parameter_form() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[4:3m");
    feed(&mut t, "\x1bP$qm\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r0;4:3m\x1b\\");
}

#[test]
fn decrqss_reports_explicit_colours() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[38;2;10;20;30;48;2;40;50;60m");
    feed(&mut t, "\x1bP$qm\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r0;38;2;10;20;30;48;2;40;50;60m\x1b\\");
}

/// Defect I9-a: an indexed colour reports as the index it was set with, not as the triple
/// it resolved to. Every spelling `apply_sgr` accepts is listed, because the report and the
/// parser are meant to be inverses — including the background forms, which Pass 2 never
/// measured but which lost the index by the same line of code.
#[test]
fn decrqss_reports_an_indexed_colour_as_its_index() {
    for (set, expect) in [
        ("\x1b[31m", "0;31"),
        ("\x1b[91m", "0;91"),
        ("\x1b[41m", "0;41"),
        ("\x1b[101m", "0;101"),
        ("\x1b[38;5;9m", "0;38;5;9"),
        ("\x1b[48;5;200m", "0;48;5;200"),
        // `38;5;n` for n < 16 names an ANSI slot but was not spelled as one, so it comes
        // back the way it was written — replaying either form paints the same colour.
        ("\x1b[38;5;1m", "0;38;5;1"),
        ("\x1b[1;31m", "0;1;31"),
    ] {
        let mut t = term(20, 5);
        feed(&mut t, set);
        feed(&mut t, "\x1bP$qm\x1b\\");
        let reply = String::from_utf8(t.state.reply.clone()).unwrap();
        assert_eq!(reply, format!("\x1bP1$r{expect}m\x1b\\"), "readback of {set:?}");
    }
}

/// The other half of that decision: the spelling is **remembered**, never recovered. A
/// truecolour value that happens to equal a palette entry must not come back as that entry
/// — the design forbids the rewrite, and avoiding it is why the index lives on the pen
/// instead of being reconstructed by scanning `ansi`.
#[test]
fn a_truecolour_pen_that_collides_with_the_palette_still_reports_a_triple() {
    let mut t = term(20, 5);
    let red = t.state.ansi[1];
    let (r, g, b) = ((red >> 24) & 0xff, (red >> 16) & 0xff, (red >> 8) & 0xff);
    feed(&mut t, &format!("\x1b[38;2;{r};{g};{b}m"));
    feed(&mut t, "\x1bP$qm\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, format!("\x1bP1$r0;38;2;{r};{g};{b}m\x1b\\"));
}

/// SGR 39/49 drop the remembered index with the colour, or a default pen would keep
/// reporting the last indexed colour set before it.
#[test]
fn a_default_pen_reports_no_colour_after_an_indexed_one() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31;41m\x1b[39;49m\x1bP$qm\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r0m\x1b\\");
}

/// DECSCUSR `0` means "the terminal's own default", which is precisely what `None`
/// records — the user's setting, untouched by any application. Reporting it is a real
/// answer, not a refusal in disguise, and it round-trips.
#[test]
fn decrqss_reports_the_cursor_style_including_the_users_own_default() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP$q q\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r0 q\x1b\\");

    t.state.reply.clear();
    feed(&mut t, "\x1b[3 q");
    feed(&mut t, "\x1bP$q q\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP1$r3 q\x1b\\");
}

/// DECSCL is not implemented, so it is refused outright. A program that saves and
/// restores writes back whatever it is told, so a guessed value would not stay a
/// guess — it would become the terminal's state.
#[test]
fn decrqss_refuses_a_setting_it_does_not_implement() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP$q\"p\x1b\\");
    let reply = String::from_utf8(t.state.reply.clone()).unwrap();
    assert_eq!(reply, "\x1bP0$r\x1b\\");
}

// --- DCS: the sequences we refuse ---

/// tmux control-mode passthrough is deliberately not implemented — this terminal is
/// the *outer* one, so honouring it would mean executing an unwrapped payload as
/// terminal input for a case that should not arise. The bar a refusal still has to
/// clear is this one: the payload is consumed, nothing is replied, and not a byte of
/// it reaches the screen.
#[test]
fn a_tmux_passthrough_is_consumed_without_reply_or_leaking_onto_the_screen() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bPtmux;set -g status off\x1b\\ok");
    assert!(t.state.reply.is_empty(), "got {:?}", t.state.reply);
    assert_eq!(t.cell(0, 0).unwrap().ch, 'o', "payload leaked onto the screen");
    assert_eq!(t.cell(1, 0).unwrap().ch, 'k');
}

/// The limitation that goes with the refusal above, pinned so it is not mistaken for
/// a bug in this terminal. tmux's passthrough escapes an inner ESC by doubling it,
/// but ECMA-48 ends a control string at the *first* ESC and `vte` implements exactly
/// that — so a passthrough carrying an escape sequence cannot be swallowed whole by
/// any conforming parser, this one included, and its tail is read as ordinary input.
/// Only tmux, which special-cases the doubling, can undo it. Nothing in `Perform` can
/// change this: the framing belongs to the DFA, not to the terminal.
#[test]
fn a_tmux_passthrough_carrying_an_escape_ends_at_that_escape() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bPtmux;\x1b\x1b[31mred\x1b\\");
    assert!(t.state.reply.is_empty(), "got {:?}", t.state.reply);
    // The tail is parsed as the terminal input it now is — the SGR takes effect.
    assert_eq!(t.cell(0, 0).unwrap().ch, 'r');
}

/// Sixel is not implemented and primary DA already declines to advertise it. Its
/// payload is long and full of bytes that would read as text, so the test that
/// matters is that the parser knows where the sequence ended: text written after it
/// must land in column zero.
#[test]
fn sixel_data_is_consumed_and_the_parser_resumes_in_the_right_place() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bPq#0;2;0;0;0#0~~@@vv@@~~@@~~$\x1b\\ok");
    assert!(t.state.reply.is_empty(), "got {:?}", t.state.reply);
    assert_eq!(t.cell(0, 0).unwrap().ch, 'o');
    assert_eq!(t.cell(1, 0).unwrap().ch, 'k');
}

/// A DCS this terminal answers must leave the parser in exactly the same place as one
/// it ignores. `hello` lands in column zero either way, or the sequence boundary was
/// misread.
#[test]
fn text_after_a_dcs_resumes_at_the_cursor() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1bP+q436f\x1b\\hello");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'h');
    assert_eq!(t.cell(4, 0).unwrap().ch, 'o');
}

// --- BEL ---

/// Every `precmd` that sets the window title ends its OSC with a BEL. That byte is
/// the string's *terminator*, not a bell — a terminal that rang for it would beep on
/// every prompt, and any visual bell built on `state.bell` would strobe. This is the
/// test that decides whether the bell edge the model already reports is trustworthy.
#[test]
fn setting_the_window_title_does_not_ring_the_bell() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b]0;my title\x07");
    assert_eq!(t.state.title, "my title");
    assert!(!t.state.bell, "the OSC string terminator rang the bell");
}

#[test]
fn a_bare_bel_byte_rings_the_bell_and_claims_no_column() {
    let mut t = term(20, 5);
    feed(&mut t, "a\x07b");
    assert!(t.state.bell);
    assert_eq!(line(&t, 0), "ab");
}

// --- IRM (CSI 4 h / CSI 4 l) ---

/// Insert mode. `smir`/`rmir` come free with `use=xterm-256color`, so our terminfo
/// entry has always promised this: text printed under it shifts the tail of the line
/// right instead of overwriting it.
#[test]
fn insert_mode_shifts_the_rest_of_the_line_right() {
    let mut t = term(10, 3);
    feed(&mut t, "abcd\r\x1b[4hXY");
    assert_eq!(line(&t, 0), "XYabcd");
    assert_eq!(t.cursor(), (2, 0), "the cursor still advances by what it wrote");
}

#[test]
fn replace_mode_is_the_default_and_rmir_returns_to_it() {
    let mut t = term(10, 3);
    feed(&mut t, "abcd\rX");
    assert_eq!(line(&t, 0), "Xbcd", "output must overwrite until IRM is set");
    feed(&mut t, "\x1b[4h\r\x1b[4lZ");
    assert_eq!(line(&t, 0), "Zbcd", "CSI 4 l must go back to overwriting");
}

/// A double-width character claims two columns, so it has to open two.
#[test]
fn insert_mode_opens_two_columns_for_a_wide_character() {
    let mut t = term(10, 3);
    feed(&mut t, "abcd\r\x1b[4h中");
    assert_eq!(t.cell(0, 0).unwrap().ch, '中');
    assert!(t.cell(1, 0).unwrap().is_wide_trail());
    assert_eq!(t.cell(2, 0).unwrap().ch, 'a', "the tail moved one column, not two");
}

/// The insert happens inside the row: what runs off the right edge is dropped, not
/// wrapped onto the next line.
#[test]
fn insert_mode_pushes_the_tail_off_the_right_edge() {
    let mut t = term(5, 3);
    feed(&mut t, "abcde\r\x1b[4hX");
    assert_eq!(line(&t, 0), "Xabcd");
    assert_eq!(line(&t, 1), "", "insert mode must not spill onto the next row");
}

// --- LNM (CSI 20 h / CSI 20 l) ---

/// A program that prints bare `\n` under LNM must get the carriage return too —
/// without it its output marches diagonally down the screen.
#[test]
fn newline_mode_makes_a_bare_line_feed_return_the_carriage() {
    let mut t = term(10, 3);
    feed(&mut t, "\x1b[20habc\ndef");
    assert_eq!(line(&t, 0), "abc");
    assert_eq!(line(&t, 1), "def");
}

#[test]
fn a_bare_line_feed_stays_in_its_column_by_default() {
    let mut t = term(10, 3);
    feed(&mut t, "abc\ndef");
    assert_eq!(line(&t, 1), "   def");
    feed(&mut t, "\x1b[20h\x1b[20l\r\nghi");
    assert_eq!(line(&t, 2), "ghi", "CSI 20 l must undo LNM");
}

// --- ANSI (non-private) DECRQM ---

#[test]
fn ansi_decrqm_reports_insert_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[4h\x1b[4$p");
    assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[4;1$y");
    t.state.reply.clear();
    feed(&mut t, "\x1b[4l\x1b[4$p");
    assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[4;2$y");
}

/// SRM (12) is not implemented, and an unimplemented ANSI mode still has to answer
/// "not recognized" rather than guessing.
#[test]
fn ansi_decrqm_reports_a_mode_we_do_not_implement_as_zero() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[12$p");
    assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[12;0$y");
}

// --- focus reporting (?1004) ---

/// neovim's `FocusGained`/`FocusLost` — and the `autoread` that reloads a file
/// edited outside the window — only fire if the terminal sends `CSI I`/`CSI O`, and
/// only for a program that asked. Nothing may go out unasked: a shell at a prompt
/// would print the bytes.
#[test]
fn focus_reports_are_silent_until_a_program_asks_for_them() {
    let mut t = term(20, 5);
    assert_eq!(t.state.focus_report(true), None);
    assert_eq!(t.state.focus_report(false), None);

    feed(&mut t, "\x1b[?1004h");
    assert_eq!(t.state.focus_report(true), Some(&b"\x1b[I"[..]));
    assert_eq!(t.state.focus_report(false), Some(&b"\x1b[O"[..]));

    feed(&mut t, "\x1b[?1004l");
    assert_eq!(t.state.focus_report(true), None);
}

#[test]
fn decrqm_reports_focus_reporting() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1004h\x1b[?1004$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?1004;1$y"
    );
}

// --- colour-scheme reporting (?2031 / ?996n) ---

/// neovim ≥ 0.10, bat and delta probe `?996n` before choosing a palette. The
/// answer is the value the shell last set — dark until it says otherwise — and
/// the model never derives it from anything: the seam is `set_color_scheme`.
#[test]
fn the_colour_scheme_query_answers_what_the_shell_last_set() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?996n");
    assert_eq!(
        t.state.reply, b"\x1b[?997;1n",
        "dark is the default until the shell says otherwise"
    );
    t.state.reply.clear();
    t.state.set_color_scheme(false);
    feed(&mut t, "\x1b[?996n");
    assert_eq!(t.state.reply, b"\x1b[?997;2n", "light once the shell set light");
}

/// The unsolicited half has `focus_report`'s shape: bytes owed on a theme flip,
/// `None` while no program asked with `?2031`. The shell's theme-change handler
/// is the caller; nothing goes out unasked.
#[test]
fn colour_scheme_reports_are_silent_until_a_program_asks_for_them() {
    let mut t = term(20, 5);
    assert_eq!(t.state.color_scheme_report(), None);

    feed(&mut t, "\x1b[?2031h");
    assert_eq!(t.state.color_scheme_report(), Some(&b"\x1b[?997;1n"[..]));
    t.state.set_color_scheme(false);
    assert_eq!(t.state.color_scheme_report(), Some(&b"\x1b[?997;2n"[..]));

    feed(&mut t, "\x1b[?2031l");
    assert_eq!(t.state.color_scheme_report(), None);
}

#[test]
fn decrqm_reports_colour_scheme_reporting() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2031$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2031;2$y",
        "recognized and reset before a program asks"
    );
    t.state.reply.clear();
    feed(&mut t, "\x1b[?2031h\x1b[?2031$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2031;1$y"
    );
}

/// Both resets take the reporting mode down — a dead program must not leave the
/// shell sending scheme reports at its successor — and neither touches the
/// light/dark value, which is the OS's truth rather than the program's mode.
#[test]
fn resets_clear_scheme_reporting_but_keep_the_shells_value() {
    let mut t = term(20, 5);
    t.state.set_color_scheme(false);
    feed(&mut t, "\x1b[?2031h\x1b[!p");
    assert_eq!(t.state.color_scheme_report(), None, "DECSTR clears ?2031");
    feed(&mut t, "\x1b[?996n");
    assert_eq!(t.state.reply, b"\x1b[?997;2n", "the value survives DECSTR");
    t.state.reply.clear();
    feed(&mut t, "\x1b[?2031h\x1bc");
    assert_eq!(t.state.color_scheme_report(), None, "RIS clears ?2031");
    feed(&mut t, "\x1b[?996n");
    assert_eq!(t.state.reply, b"\x1b[?997;2n", "the value survives RIS");
}

// --- grapheme clustering (?2027) ---

/// `?2027` is **set by default and settable**, since `R7-02g` landed the machinery.
///
/// The inversion of `decrqm_reports_grapheme_clustering_as_permanently_reset`, which
/// answered DECRQM status 4 ("recognized, will not be set") and carried the flip
/// contract in its own doc comment. Default *set* is the parity reading, measured
/// rather than chosen: rio ships `grapheme_clustering_default: true`
/// (`crosswords/mod.rs:522`) and its own comment there says the mode "lives on the
/// terminal, not the grid, matching ghostty and contour". A terminal whose width is
/// cluster-aware and which answered "permanently reset" would now be lying in the
/// opposite direction.
#[test]
fn decrqm_reports_grapheme_clustering_as_set_and_settable() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2027$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2027;1$y",
        "set by default — was status 4, permanently reset, before the machinery landed"
    );
    t.state.reply.clear();
    feed(&mut t, "\x1b[?2027l\x1b[?2027$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2027;2$y",
        "an `l` reaches the same field the report reads"
    );
    t.state.reply.clear();
    feed(&mut t, "\x1b[?2027h\x1b[?2027$p");
    assert_eq!(String::from_utf8(t.state.reply.clone()).unwrap(), "\x1b[?2027;1$y");
}

/// And the mode **does** what it reports, which is the half a status byte cannot show:
/// reset, the same family emoji goes back to costing one cell per person.
#[test]
fn resetting_grapheme_clustering_returns_the_legacy_width() {
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let mut t = term(20, 5);
    feed(&mut t, family);
    assert_eq!(t.cursor().0, 2, "clustered by default");

    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2027l");
    feed(&mut t, family);
    assert_eq!(t.cursor().0, 8, "reset: four wide cells, one per person");

    // And `RIS` puts the default back, where DECSTR leaves the program's choice alone.
    feed(&mut t, "\x1bc");
    feed(&mut t, family);
    assert_eq!(t.cursor().0, 2, "RIS restores the default");
}

/// The fallback, R7-02a's shape: this session's mode sequences are invisible to
/// the screen and silent unless queried. A program that sends none of them sees
/// byte-identical output; one that sends the mode halves by accident draws the
/// same screen with the same pen and hears nothing back.
#[test]
fn the_scheme_and_grapheme_modes_never_reach_the_screen() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31mab\x1b[?2031h\x1b[?2027h\x1b[?2031lcd");
    assert_eq!(line(&t, 0), "abcd");
    assert_eq!(t.cursor(), (4, 0));
    assert_eq!(t.state.reply, b"", "the mode sets answer nothing at all");
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        t.cell(3, 0).unwrap().fg,
        "the pen the program was drawing with survives all three"
    );
}

/// The same fallback for `R7-02e`'s seven sequences, and the proof is byte equality
/// against a run that never sends them: **a program that sends none of these sees
/// exactly what it saw before this session existed.**
///
/// Every arm added here is either a query (silent until asked), a mode bit (silent
/// until set), or a reset of something a set had to change first. None of them
/// prints, moves the cursor, or touches the pen — which is what makes the whole
/// group safe to add to a terminal shipping a beta.
#[test]
fn none_of_this_sessions_sequences_reach_the_screen() {
    let plain = {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[31mab\x1b[32mcd");
        (line(&t, 0), t.cursor(), t.cell(0, 0).unwrap().fg, t.cell(3, 0).unwrap().fg)
    };
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31mab");
    // The resets, the title stack, the size reports that need no query, and the
    // notification arms — interleaved with the drawing rather than bracketing it.
    feed(&mut t, "\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\");
    feed(&mut t, "\x1b[22;0t\x1b[23;0t\x1b[21t\x1b[19t");
    feed(&mut t, "\x1b]9;a build finished\x07\x1b]777;notify;mt;done\x1b\\");
    feed(&mut t, "\x1b[32mcd");
    assert_eq!(
        (line(&t, 0), t.cursor(), t.cell(0, 0).unwrap().fg, t.cell(3, 0).unwrap().fg),
        plain,
        "one of this session's sequences reached the screen"
    );
    assert_eq!(t.state.reply, b"", "none of them answers unasked — `21 t` least of all");
    // The two that *do* leave state leave it where the shell can see it and the
    // screen cannot, which is the seam this whole group is built on.
    assert!(t.state.notification.is_some(), "the notification arm was reached at all");
}

// --- alternate scroll (?1007) ---

/// The wheel over `less`, `man` or `git log` pages the program, because the
/// alternate screen has no history of its own to scroll.
#[test]
fn alternate_scroll_turns_the_wheel_into_arrow_keys_on_the_alternate_screen() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1007h");
    assert_eq!(
        t.state.alternate_scroll_keys(true),
        None,
        "the primary screen keeps its own scrollback"
    );

    feed(&mut t, "\x1b[?1049h");
    assert_eq!(t.state.alternate_scroll_keys(true), Some(&b"\x1b[A"[..]));
    assert_eq!(t.state.alternate_scroll_keys(false), Some(&b"\x1b[B"[..]));

    feed(&mut t, "\x1b[?1049l");
    assert_eq!(
        t.state.alternate_scroll_keys(true),
        None,
        "leaving the alternate screen gives the wheel back to the scrollback"
    );
}

/// Exactly the bytes `less` sends on the way in: `?1049h` for the alternate screen
/// and `?1h` for `smkx`. It never asks for `?1007` — and neither does `man`, `git
/// log` or any other pager — so a wheel that waits to be asked never turns at all.
#[test]
fn a_pager_gets_the_wheel_without_asking_for_alternate_scroll() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1049h\x1b[?1h");
    assert_eq!(t.state.alternate_scroll_keys(true), Some(&b"\x1bOA"[..]));
    assert_eq!(t.state.alternate_scroll_keys(false), Some(&b"\x1bOB"[..]));
}

/// The hazard the mode's first condition used to guard, now guarded by its second:
/// arrows synthesised at a shell prompt arrive in the line editor as history recall.
/// `alternate_active()` is the only thing keeping them out, so it is asserted on its
/// own — including with `?1007` explicitly set, which is the case a reader would
/// otherwise assume the default was doing the work for.
#[test]
fn the_wheel_is_the_terminals_own_on_the_primary_screen() {
    let mut t = term(20, 5);
    assert_eq!(t.state.alternate_scroll_keys(true), None);
    feed(&mut t, "\x1b[?1007h");
    assert_eq!(
        t.state.alternate_scroll_keys(true),
        None,
        "the primary screen keeps its own scrollback even when asked"
    );
}

/// Defaulting the mode on is only defensible while a program can still say no.
#[test]
fn a_program_can_refuse_alternate_scroll() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1049h\x1b[?1007l");
    assert_eq!(t.state.alternate_scroll_keys(true), None);

    feed(&mut t, "\x1b[?1007h");
    assert_eq!(
        t.state.alternate_scroll_keys(true),
        Some(&b"\x1b[A"[..]),
        "and take it back"
    );
}

/// Both resets restore the mode's *default*, not zero — the shape alacritty
/// (`mode.insert(TermMode::default())`) and qwertty (`ModeState::reset` from
/// `self.default`) both have. A soft reset that cleared it instead would leave the
/// wheel dead for every pager launched afterwards, with nothing on screen to say why.
#[test]
fn a_reset_leaves_alternate_scroll_at_its_default() {
    for reset in ["\x1b[!p", "\x1bc"] {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?1007l");
        feed(&mut t, reset);
        feed(&mut t, "\x1b[?1049h");
        assert_eq!(
            t.state.alternate_scroll_keys(true),
            Some(&b"\x1b[A"[..]),
            "{reset:?} left the wheel dead"
        );
    }
}

/// `less` sends `smkx` on the way in, which sets DECCKM. An arrow in the CSI form
/// while the program expects SS3 is a key it does not recognize.
#[test]
fn alternate_scroll_follows_the_cursor_key_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1007h\x1b[?1049h\x1b[?1h");
    assert_eq!(t.state.alternate_scroll_keys(true), Some(&b"\x1bOA"[..]));
    assert_eq!(t.state.alternate_scroll_keys(false), Some(&b"\x1bOB"[..]));
}

/// A program that asked to see the wheel gets the wheel. Synthesising arrows on top
/// of its own button 4/5 report would deliver every notch twice.
#[test]
fn alternate_scroll_yields_to_a_program_tracking_the_mouse() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1007h\x1b[?1049h\x1b[?1000h");
    assert_eq!(t.state.alternate_scroll_keys(true), None);
    feed(&mut t, "\x1b[?1000l");
    assert_eq!(
        t.state.alternate_scroll_keys(true),
        Some(&b"\x1b[A"[..]),
        "the wheel comes back when the program stops tracking"
    );
}

#[test]
fn decrqm_reports_alternate_scroll() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1007h\x1b[?1007$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?1007;1$y"
    );
}

// --- synchronized output (?2026) ---

/// The bit a program brackets its redraw with. Nothing in the model changes while it
/// is set — the whole effect is on the *renderer*, which stops presenting — so the
/// only thing to assert here is that the bracket is tracked exactly.
#[test]
fn a_synchronized_block_is_tracked_from_open_to_close() {
    let mut t = term(20, 5);
    assert!(!t.state.synchronized_output(), "off until asked for");

    feed(&mut t, "\x1b[?2026h");
    assert!(t.state.synchronized_output());
    // The point of the mode: the writes inside it still land in the model. Holding
    // *bytes* back would break every program that reads the screen it just drew.
    feed(&mut t, "half");
    assert_eq!(line(&t, 0), "half");
    assert!(t.state.synchronized_output(), "still assembling");

    feed(&mut t, "\x1b[?2026l");
    assert!(!t.state.synchronized_output());
}

/// The renderer force-closes a block that outlived its deadline, and the mode bit is
/// the terminal's own answer to "am I still holding frames?" — so it has to be
/// clearable from outside the parser, and the later `l` has to be a harmless no-op.
#[test]
fn a_block_can_be_closed_from_outside_the_parser() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2026h");
    t.state.end_synchronized_output();
    assert!(!t.state.synchronized_output());

    feed(&mut t, "\x1b[?2026l");
    assert!(!t.state.synchronized_output(), "the late `l` changes nothing");
}

/// tmux and neovim both probe before they use it: a terminal that answers `0` gets
/// the unsynchronized path, so an unreported mode is a mode nobody sends.
#[test]
fn decrqm_reports_synchronized_output() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2026h\x1b[?2026$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2026;1$y"
    );

    t.state.reply.clear();
    feed(&mut t, "\x1b[?2026l\x1b[?2026$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2026;2$y",
        "reset must read back as reset, not as unrecognized"
    );
}

// --- resets cover the modes added above ---

/// `?1007` is deliberately not asserted here: it is the one mode in both resets whose
/// cleared state is its default rather than off, so it is measured on its own in
/// `a_reset_leaves_alternate_scroll_at_its_default` — for DECSTR and RIS alike.
#[test]
fn a_soft_reset_clears_insert_focus_and_synchronized_output() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[4h\x1b[20h\x1b[?1004h\x1b[?2026h");
    feed(&mut t, "\x1b[!p"); // DECSTR
    feed(&mut t, "abcd\rX");
    assert_eq!(line(&t, 0), "Xbcd", "DECSTR must leave insert mode");
    assert_eq!(t.state.focus_report(true), None);
    assert!(
        !t.state.synchronized_output(),
        "DECSTR is what a wedged program's successor sends; a block left open is \
         exactly the wedge it must clear"
    );
}

/// Defect Q2-a: DECSTR used to clear LNM, which the specification does not list among
/// its effects. RIS still clears it — `ris_clears_insert_focus_and_newline_mode` below is
/// the guard for that half, and the pair is the point.
#[test]
fn a_soft_reset_keeps_newline_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[20h\x1b[!p");
    assert!(t.state.newline_mode(), "DECSTR must leave LNM as it found it");
    feed(&mut t, "\x1b[1;1Hq\nz");
    assert_eq!(line(&t, 1), "z", "and the mode must still act: LF carries the carriage");
}

#[test]
fn ris_clears_insert_focus_and_newline_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[4h\x1b[20h\x1b[?1004h\x1b[?1007h\x1b[?2026h");
    feed(&mut t, "\x1bc"); // RIS
    assert_eq!(t.state.focus_report(true), None);
    assert!(!t.state.synchronized_output(), "RIS must release the screen");
    feed(&mut t, "abcd\rX");
    assert_eq!(line(&t, 0), "Xbcd", "RIS must leave insert mode");
    feed(&mut t, "\r\nq\nz");
    assert_eq!(line(&t, 2), " z", "RIS must leave newline mode");
}

// --- DECOM: origin mode (`?6`) ---

/// The mode's whole point. A program that reserves a header row, sets a scroll
/// region under it and then addresses row 1 means *the region's* first row — that
/// is how a full-screen program keeps its header still while the body scrolls.
/// Without DECOM every one of those `CUP`s lands on the header instead.
#[test]
fn origin_mode_addresses_rows_from_the_top_margin() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[3;5r"); // region rows 3..5 (1-based) = index 2..=4
    feed(&mut t, "\x1b[?6h");
    feed(&mut t, "\x1b[1;1HX");
    assert_eq!(line(&t, 2), "X", "row 1 under DECOM is the region's first row");
    feed(&mut t, "\x1b[2;1HY");
    assert_eq!(line(&t, 3), "Y");
    // VPA addresses through the same origin. It moves the row alone, so the
    // carriage return is the test's, not the mode's.
    feed(&mut t, "\r\x1b[3dZ");
    assert_eq!(line(&t, 4), "Z", "VPA must travel through the origin too");
}

/// The other half of the mode: the region is a cage, not just an offset. A program
/// that miscounts its own rows must not be able to scribble on the header it went
/// to the trouble of reserving.
#[test]
fn origin_mode_confines_the_cursor_to_the_region() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[3;5r\x1b[?6h");
    feed(&mut t, "\x1b[99;1H");
    assert_eq!(t.cursor(), (0, 4), "CUP past the region stops at its bottom");
    feed(&mut t, "\x1b[99B");
    assert_eq!(t.cursor(), (0, 4), "CUD cannot fall out of the region");
    feed(&mut t, "\x1b[99A");
    assert_eq!(t.cursor(), (0, 2), "CUU cannot climb out of the region");
}

/// CNL/CPL (`CSI E` / `CSI F`): the Ink family repaints its frame by rewinding
/// with `CSI F`, so the pair is CUD/CUU with the carriage returned.
#[test]
fn cnl_and_cpl_move_the_cursor_and_return_the_carriage() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[3;5Habc");
    assert_eq!(t.cursor(), (7, 2));
    feed(&mut t, "\x1b[2E");
    assert_eq!(t.cursor(), (0, 4), "CNL is CUD plus a carriage return");
    feed(&mut t, "abc\x1b[F");
    assert_eq!(t.cursor(), (0, 3), "CPL without a count moves one line");
    feed(&mut t, "\x1b[99F");
    assert_eq!(t.cursor(), (0, 0), "CPL stops at the top of the page");
    feed(&mut t, "\x1b[99E");
    assert_eq!(t.cursor(), (0, 5), "CNL stops at the bottom of the page");
}

/// CNL/CPL take the margin rule from `set_row`, the body CUU/CUD share: with DECOM
/// off a scroll margin does not stop the move — the divergence the `'A'` arm
/// documents — and under DECOM the region cages it. The pair must not drift from
/// CUU/CUD, whichever way that divergence is later decided.
#[test]
fn cnl_and_cpl_move_like_cuu_and_cud_at_the_margins() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[3;5r\x1b[4;5H\x1b[99E");
    assert_eq!(
        t.cursor(),
        (0, 5),
        "with DECOM off CNL sails past the bottom margin, as CUD does"
    );
    feed(&mut t, "\x1b[4;5H\x1b[99F");
    assert_eq!(
        t.cursor(),
        (0, 0),
        "with DECOM off CPL sails past the top margin, as CUU does"
    );
    feed(&mut t, "\x1b[?6h\x1b[99E");
    assert_eq!(t.cursor(), (0, 4), "under DECOM CNL stops at the region's bottom");
    feed(&mut t, "\x1b[99F");
    assert_eq!(t.cursor(), (0, 2), "under DECOM CPL stops at the region's top");
}

/// R4c-01's arity rule covers the new pair: a surplus parameter makes it a
/// different control function, and the sequence is dropped whole.
#[test]
fn a_surplus_parameter_drops_cnl_and_cpl() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[3;3H\x1b[1;1E");
    assert_eq!(t.cursor(), (2, 2), "a two-parameter CNL is not a CNL");
    feed(&mut t, "\x1b[1;1F");
    assert_eq!(t.cursor(), (2, 2), "a two-parameter CPL is not a CPL");
}

/// With DECOM off a scroll region is only a scrolling boundary: addressing is the
/// page's, and the cursor is free to sit outside the region entirely.
#[test]
fn addressing_is_absolute_again_once_origin_mode_is_off() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[3;5r\x1b[?6h\x1b[?6l");
    feed(&mut t, "\x1b[1;1HX");
    assert_eq!(line(&t, 0), "X");
    feed(&mut t, "\x1b[6;1HY");
    assert_eq!(line(&t, 5), "Y", "the cursor may sit below the region");
}

/// DECSTBM homes the cursor, and *where* home is is exactly what DECOM decides.
#[test]
fn decstbm_homes_to_the_page_without_origin_mode_and_to_the_region_with_it() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[4;6H\x1b[3;5r");
    assert_eq!(t.cursor(), (0, 0), "without DECOM home is the page's top-left");
    feed(&mut t, "\x1b[?6h\x1b[4;6H\x1b[2;4r");
    assert_eq!(t.cursor(), (0, 1), "under DECOM home is the region's top-left");
}

/// Switching the mode either way homes the cursor: the coordinates it was sitting
/// on mean something different the instant the mode changes, so leaving it where
/// it was would put it at an address neither the program nor the terminal meant.
#[test]
fn switching_origin_mode_homes_the_cursor() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[3;5r\x1b[6;1H");
    feed(&mut t, "\x1b[?6h");
    assert_eq!(t.cursor(), (0, 2));
    feed(&mut t, "\x1b[4;1H\x1b[?6l");
    assert_eq!(t.cursor(), (0, 0));
}

#[test]
fn decrqm_reports_origin_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?6h\x1b[?6$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?6;1$y"
    );
}

/// A program that died holding DECOM must not leave every later `CUP` offset.
#[test]
fn a_reset_returns_addressing_to_absolute() {
    for reset in ["\x1bc", "\x1b[!p"] {
        let mut t = term(10, 6);
        feed(&mut t, "\x1b[3;5r\x1b[?6h");
        feed(&mut t, reset);
        // A fresh region after the reset: without it both resets clear the region
        // and absolute and relative addressing would agree by accident.
        feed(&mut t, "\x1b[3;5r\x1b[1;1HX");
        assert_eq!(line(&t, 0), "X", "{reset:?} left origin mode on");
    }
}

/// `CSI ? Pm r` is XTRESTORE — "put these private modes back" — not DECSTBM. It
/// used to reach the scroll-region arm, where `?1r` looked like a legal region and
/// homed the cursor. Same story for `CSI ? Pm s` (XTSAVE) against SCOSC below.
#[test]
fn the_private_forms_of_r_and_s_are_not_decstbm_and_scosc() {
    let mut t = term(10, 6);
    feed(&mut t, "\x1b[4;5H");
    feed(&mut t, "\x1b[?1r\x1b[?1049s");
    assert_eq!(t.cursor(), (4, 3), "XTRESTORE/XTSAVE moved the cursor");
    // The region is still the whole page: a line feed on the last row scrolls it.
    feed(&mut t, "\x1b[6;1HL5\n");
    assert_eq!(line(&t, 5), "", "the scroll region was quietly changed");
}

// --- SCOSC / SCORC (`CSI s` / `CSI u`) ---

/// The ANSI spelling of the save/restore every prompt and progress bar uses. Only
/// `ESC 7`/`ESC 8` were handled, so a `CSI s` was dropped and the matching `CSI u`
/// walked the cursor back to wherever the last `ESC 7` had been — or to the origin.
#[test]
fn csi_s_and_csi_u_save_and_restore_the_cursor() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[3;7H\x1b[s\x1b[1;1HX\x1b[uY");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'X');
    assert_eq!(
        t.cell(6, 2).unwrap().ch,
        'Y',
        "CSI u did not return to the cell CSI s saved"
    );
}

/// One slot, shared with DECSC, the way xterm shares it — a program that saves with
/// one spelling and restores with the other must not find the slot empty.
#[test]
fn the_ansi_and_dec_save_slots_are_the_same_one() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[2;3H\x1b7\x1b[1;1H\x1b[uX");
    assert_eq!(
        t.cell(2, 1).unwrap().ch,
        'X',
        "CSI u must see what ESC 7 saved"
    );
    feed(&mut t, "\x1b[4;5H\x1b[s\x1b[1;1H\x1b8Y");
    assert_eq!(
        t.cell(4, 3).unwrap().ch,
        'Y',
        "ESC 8 must see what CSI s saved"
    );
}

/// The pen rides along, the same as DECSC's.
#[test]
fn csi_u_restores_the_pen_as_well_as_the_position() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31m\x1b[s\x1b[0m\x1b[uX");
    assert_ne!(
        t.cell(0, 0).unwrap().fg,
        t.state.theme.fg,
        "CSI u must restore the saved pen"
    );
}

// --- `?1048`: save/restore the cursor as a private mode ---

/// xterm splits the three: `1047` switches the screen, `1048` saves the cursor,
/// `1049` is both. Only the screen switch was handled, so a program that used the
/// cursor half alone got nothing at all.
#[test]
fn private_1048_saves_and_restores_the_cursor_without_switching_screens() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[3;7H\x1b[?1048h\x1b[1;1HX\x1b[?1048lY");
    assert_eq!(t.cell(0, 0).unwrap().ch, 'X');
    assert_eq!(t.cell(6, 2).unwrap().ch, 'Y');
    assert!(
        !t.state.alternate_active(),
        "1048 is the cursor half alone — it must not switch the screen"
    );
}

/// `1049` is "save the cursor *and* switch", and the cursor it restores on the way
/// back is the one from before the switch — which is what a program relies on when
/// it exits and expects the shell prompt to still be where it left it.
#[test]
fn private_1049_restores_the_cursor_it_switched_away_from() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[3;7H\x1b[?1049h");
    assert_eq!(t.cursor(), (0, 0), "the alternate screen starts at its home");
    feed(&mut t, "\x1b[5;5H\x1b[?1049l");
    assert_eq!(t.cursor(), (6, 2), "1049 must put the cursor back");
}

// --- application keypad: DECKPAM / DECKPNM and `?66` ---

/// `xterm-256color`'s `smkx` is `\E[?1h\E=` and `rmkx` is `\E[?1l\E>`, so every
/// curses program on the machine sends `ESC =` on the way in. Half of it was being
/// dropped on the floor.
#[test]
fn smkx_sets_both_the_cursor_key_mode_and_the_keypad_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1h\x1b=");
    assert!(t.state.application_cursor);
    assert!(t.state.application_keypad());
    feed(&mut t, "\x1b[?1l\x1b>");
    assert!(!t.state.application_cursor);
    assert!(!t.state.application_keypad());
}

/// DECNKM (`?66`) is the private-mode spelling of the same bit, and the two must
/// not drift: a program may set with one and clear with the other.
#[test]
fn decnkm_is_the_private_mode_spelling_of_the_keypad_bit() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?66h");
    assert!(t.state.application_keypad());
    feed(&mut t, "\x1b[?66$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?66;1$y"
    );
    feed(&mut t, "\x1b>");
    assert!(!t.state.application_keypad(), "ESC > clears what ?66 set");
}

/// A program that died in application keypad mode must not leave the user's keypad
/// sending `ESC O q` instead of `1`.
#[test]
fn a_reset_leaves_the_keypad_numeric() {
    for reset in ["\x1bc", "\x1b[!p"] {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b=");
        feed(&mut t, reset);
        assert!(
            !t.state.application_keypad(),
            "{reset:?} left the keypad in application mode"
        );
    }
}

// --- X10 mouse reporting (`?9`) ---

/// X10 is press-only. It still has to make `active()` true — a program running it
/// owns the pointer, and the terminal must not start a selection under it — while
/// `wants(Release)` goes false, which is the shape change `wants` needed.
#[test]
fn mode_9_is_x10_press_only_reporting() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?9h");
    assert!(
        t.state.mouse.active(),
        "the child owns the pointer under X10"
    );
    assert!(t.state.mouse.wants(MouseEvent::Press));
    assert!(
        !t.state.mouse.wants(MouseEvent::Release),
        "X10 sends no release report at all"
    );
    feed(&mut t, "\x1b[?9$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?9;1$y"
    );
    feed(&mut t, "\x1b[?9l");
    assert!(!t.state.mouse.active());
}

/// The resets already clear the whole `Tracking`, and X10 must ride along with it.
#[test]
fn a_reset_stops_x10_reporting() {
    for reset in ["\x1bc", "\x1b[!p"] {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?9h");
        feed(&mut t, reset);
        assert!(!t.state.mouse.active(), "{reset:?} left X10 reporting on");
    }
}

/// `put_run` is `put_ext` cell for cell, and the skip test it shares has to compare
/// **colour** as well as character. The `bg` half of that was witnessed by nothing.
///
/// The oracle cannot stand in, and not for want of seeds: it does not compare colour at
/// all, by design — `our_attrs` is six booleans, because mt-core resolves `fg`/`bg` at
/// write time through the theme while the reference engines store the instruction and
/// resolve at draw time, so a colour comparison would measure whose palette is whose.
/// Striking `old.bg == bg` from the run's skip test left every mt-core test green at any
/// seed count (R1-04, `LEDGER.md:108`).
///
/// The repeated *word* is what makes this reach the bulk path at all: `put_run` is taken
/// only for a plain pen and narrow characters, so `screen.rs`'s own `put` tests all go
/// through `put_ext` and cannot witness it.
#[test]
fn a_reprint_of_the_same_word_under_a_new_background_is_not_skipped() {
    let mut t = term(20, 2);
    feed(&mut t, "hello");
    let before = t.cell(0, 0).unwrap().bg;

    // Same characters, same foreground, same attributes. Only the background moves.
    feed(&mut t, "\r\x1b[41mhello");

    for col in 0..5 {
        let cell = t.cell(col, 0).unwrap();
        assert_ne!(
            cell.bg, before,
            "the bulk path skipped column {col}: a rewrite that changed only the background"
        );
    }
}

// --- The kitty keyboard protocol's flag stack (M7) and modifyOtherKeys (M8) ---
//
// Four operations, and they are four features: a program that queries and gets no
// answer falls back correctly, and a program that pushes onto a stack that never pops
// is worse off than one that was never offered the protocol. Each gets its own guard.
// The bytes a keystroke then produces are `mt_shell::keys`'s half of the seam and are
// guarded there — nothing in this file encodes a key.

#[test]
fn a_pushed_kitty_flag_level_becomes_the_flags_in_effect() {
    let mut t = term(20, 5);
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0);
    feed(&mut t, "\x1b[>1u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1);
    feed(&mut t, "\x1b[>17u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 17, "the new top");
}

#[test]
fn popping_a_kitty_level_restores_the_one_beneath_it() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>1u\x1b[>16u");
    feed(&mut t, "\x1b[<u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        1,
        "a bare `CSI < u` pops one level"
    );
    feed(&mut t, "\x1b[>16u\x1b[>1u");
    feed(&mut t, "\x1b[<2u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1, "two at once");
}

#[test]
fn a_kitty_set_replaces_unions_and_clears_by_mode() {
    let mut t = term(20, 5);
    // 1 = replace, and it is the default a bare `CSI = flags u` takes.
    feed(&mut t, "\x1b[=17;1u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 17);
    feed(&mut t, "\x1b[=1u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1, "bare = replaces");
    // 2 = set the named bits, 3 = clear them.
    feed(&mut t, "\x1b[=16;2u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 17);
    feed(&mut t, "\x1b[=1;3u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 16);
    // A set writes the level in place: it is not a push, so one pop still empties it.
    feed(&mut t, "\x1b[<u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0);
}

/// A stack a program can grow without bound is a memory bug wearing a feature's
/// clothes. The bound is witnessed from outside: a thousand pushes and eight pops
/// must land back at no flags, which an unbounded stack cannot do.
#[test]
fn the_kitty_flag_stack_is_bounded_and_keeps_the_top_correct() {
    let mut t = term(20, 5);
    for _ in 0..1000 {
        feed(&mut t, "\x1b[>1u");
    }
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        1,
        "the level in effect is always the last one pushed"
    );
    feed(&mut t, "\x1b[>16u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        16,
        "the newest level survives the overflow, not the oldest"
    );
    feed(&mut t, "\x1b[<8u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        0,
        "eight pops empty the whole stack: nothing older than that was kept"
    );
}

#[test]
fn popping_past_the_bottom_of_the_kitty_stack_leaves_no_flags() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>1u");
    feed(&mut t, "\x1b[<99u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0);
    feed(&mut t, "\x1b[<u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        0,
        "a pop on an empty stack is a no-op, not an underflow"
    );
}

/// Three bits of the five need something this terminal cannot reach — key *release*
/// events, the base-layout key behind the one macOS reports, and a plain text key that
/// arrives at the key encoder rather than at the input method — so they are refused
/// rather than accepted and dropped. Same honesty as DA1 declining sixel.
#[test]
fn kitty_flags_this_terminal_cannot_honour_are_refused() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>31u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        kitty::SUPPORTED,
        "a program asking for all five is told which two it got"
    );
    assert_eq!(kitty::SUPPORTED, 17, "1 | 16 — see the constant for each omission");
    feed(&mut t, "\x1b[=6;2u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        kitty::SUPPORTED,
        "the unsupported bits do not sneak in through a union either"
    );
}

/// The query is the protocol's advertisement, and this is the assertion that says the
/// advertisement is true: it answers only because `mt_shell::view` passes
/// `keyboard_protocol()` to `keys::encode_with_keyboard`. Byte for byte the reply both
/// lineages give — measured, `INBOX-R7-02a.md` §2.
#[test]
fn the_kitty_query_answers_with_the_flags_in_effect() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?u");
    assert_eq!(t.state.reply, b"\x1b[?0u", "nothing set, and it says so");
    t.state.reply.clear();
    feed(&mut t, "\x1b[>1u\x1b[?u");
    assert_eq!(t.state.reply, b"\x1b[?1u");
    t.state.reply.clear();
    feed(&mut t, "\x1b[<u\x1b[?u");
    assert_eq!(t.state.reply, b"\x1b[?0u", "and it tracks the pop");
    assert!(
        KITTY_KEYBOARD_ADVERTISED,
        "the const is what makes the answer true; it names the encoder that honours it"
    );
}

#[test]
fn a_reset_clears_the_keyboard_protocol_and_a_soft_reset_keeps_the_stack() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>1u\x1b[>16u\x1b[>4;2m");
    feed(&mut t, "\x1b[!p");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        16,
        "DECSTR does not take away the stack a program pushed itself"
    );
    assert_eq!(
        t.state.keyboard_protocol().modify_other_keys(),
        0,
        "DECSTR does clear modifyOtherKeys, as wezterm's soft reset does"
    );
    feed(&mut t, "\x1b[>4;2m\x1bc");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0, "RIS clears all");
    assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
}

/// The stack belongs to the screen in both lineages. A full-screen program that
/// pushes flags and dies without popping them must not leave the shell underneath it
/// speaking a protocol the shell never asked for.
#[test]
fn the_kitty_flag_stack_belongs_to_the_screen() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>1u");
    feed(&mut t, "\x1b[?1049h");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        0,
        "the alternate screen starts with a stack of its own"
    );
    feed(&mut t, "\x1b[>16u\x1b[>17u");
    feed(&mut t, "\x1b[?1049l");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        1,
        "leaving the alternate screen leaves its unpopped levels with it"
    );
    // A repeated set must not swap a stack that did not move.
    feed(&mut t, "\x1b[?1049h\x1b[?1049h\x1b[?1049l");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1);
}

#[test]
fn modify_other_keys_records_the_level_the_program_asked_for() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>4;2m");
    assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 2);
    feed(&mut t, "\x1b[>4;1m");
    assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 1);
    // Level 0 and an omitted level both turn it off — `Some(0) => None` in wezterm.
    feed(&mut t, "\x1b[>4;0m");
    assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
    feed(&mut t, "\x1b[>4;2m\x1b[>4m");
    assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
    // xterm's other three resources select between encodings we do not vary.
    feed(&mut t, "\x1b[>1;2m");
    assert_eq!(t.state.keyboard_protocol().modify_other_keys(), 0);
}

/// The fallback, on this side of the seam: every one of these sequences is invisible
/// to the screen and answers nothing, so a program that sends them by accident — or a
/// terminal recording replayed into ours — draws exactly what it drew before.
#[test]
fn the_keyboard_protocol_sequences_never_reach_the_screen() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31mab\x1b[?u\x1b[>1u\x1b[<u\x1b[=9;2u\x1b[>4;2mcd");
    assert_eq!(line(&t, 0), "abcd");
    assert_eq!(t.cursor(), (4, 0));
    assert_eq!(
        t.state.reply, b"\x1b[?0u",
        "the query answers and the other five say nothing at all"
    );
    assert_eq!(
        t.cell(0, 0).unwrap().fg,
        t.cell(3, 0).unwrap().fg,
        "the pen the program was drawing with survives all six"
    );
}
