use super::*;
use crate::{PromptClickPlan, PromptClickTransport};

fn term(cols: u16, rows: u16) -> Term {
    Term::new(cols, rows)
}

/// Exact retained-layout baseline for S010. The release harness records the public
/// terminal sizes; this crate-local guard also reaches the cell and history header whose
/// visibility is intentionally narrower than the integration-test API.
#[test]
fn saved_cursor_ram_layout_baseline() {
    use std::mem::size_of;

    assert_eq!(size_of::<crate::screen::Cell>(), 12);
    assert_eq!(size_of::<crate::screen::HistoryLine>(), 32);
    println!("size_of_Term={}", size_of::<Term>());
    println!("size_of_TermState={}", size_of::<TermState>());
    println!("size_of_Cell={}", size_of::<crate::screen::Cell>());
    println!("size_of_Screen={}", size_of::<Screen>());
    println!(
        "size_of_HistoryLine={}",
        size_of::<crate::screen::HistoryLine>()
    );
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
    assert!(
        !t.state.wrap_pending,
        "cursor was addressed, so no wrap is pending"
    );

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
        assert_eq!(
            t.cursor(),
            before,
            "{name}: a surplus parameter still moved the caret"
        );
    }

    // The two that change content, which is why the row carried a severity.
    let mut t = term(10, 5);
    feed(&mut t, "abcde\x1b[1;1H\x1b[2;1@");
    assert_eq!(
        line(&t, 0),
        "abcde",
        "a surplus parameter on ICH still shifted the row"
    );

    let mut t = term(10, 5);
    feed(&mut t, "abcde\x1b[1;3H\x1b[0;1K");
    assert_eq!(
        line(&t, 0),
        "abcde",
        "a surplus parameter on EL still erased"
    );

    // **The negative half.** A variadic final is untouched — three parameters on `SGR` are
    // a parameter *list*, and every lineage takes them.
    let mut plain = term(10, 5);
    feed(&mut plain, "X");
    let mut styled = term(10, 5);
    feed(&mut styled, "\x1b[1;4;31mX");
    assert_eq!(
        line(&styled, 0),
        "X",
        "SGR with three parameters was rejected; it is variadic"
    );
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
    assert_eq!(
        line(&t, 1),
        "fg",
        "a private mode list was rejected as surplus parameters"
    );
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
    assert_eq!(
        t.state.screen.scrollback_len(),
        0,
        "`clear` kept saved lines"
    );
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
fn mode_1049_replaces_the_primary_dec_save_but_alternate_saves_do_not() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[2;3H\x1b7");
    feed(&mut t, "\x1b[4;5H\x1b[?1049h\x1b[1;1H\x1b7\x1b[?1049l");
    assert_eq!(
        t.cursor(),
        (4, 3),
        "alternate-screen cursor was not restored"
    );
    feed(&mut t, "\x1b8X");
    assert_eq!(
        t.cell(4, 3).unwrap().ch,
        'X',
        "1049 entry did not overwrite the primary DECSC slot"
    );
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

/// An unchanged alternate-screen redraw must keep the original cell timestamp.
#[test]
fn a_redraw_in_the_alternate_screen_does_not_re_animate_unchanged_cells() {
    let mut t = term(20, 3);
    feed(&mut t, "\x1b[?1049h");
    t.advance(b"\x1b[1;1H-- INSERT --", 1000);
    t.advance(b"\x1b[1;1H-- INSERT --", 5000);
    let c = t.cell(0, 0).unwrap();
    assert_eq!(c.birth_ms, 1000, "an identical redraw re-birthed the cell");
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
fn osc_133_prompt_click_capability_is_explicit_and_prompt_scoped() {
    let mut t = term(20, 3);
    t.advance(b"\x1b]133;A;cl=line\x07$ \x1b]133;B\x07abc", 100);
    assert_eq!(
        t.command_blocks().back().unwrap().prompt_click,
        PromptClickTransport::Line
    );

    t.advance(
        b"\r\n\x1b]133;A;cl=line;mt=click-v1\x07$ \x1b]133;B\x07x",
        200,
    );
    assert_eq!(
        t.command_blocks().back().unwrap().prompt_click,
        PromptClickTransport::Metalterm
    );

    t.advance(
        b"\r\n\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07native",
        250,
    );
    assert_eq!(
        t.command_blocks().back().unwrap().prompt_click,
        PromptClickTransport::ClickEventsAbsolute
    );

    t.advance(
        b"\r\n\x1b]133;A;cl=line;mt=click-v1;click_events=2\x07$ \x1b]133;B\x07strongest",
        275,
    );
    assert_eq!(
        t.command_blocks().back().unwrap().prompt_click,
        PromptClickTransport::ClickEventsRelative,
        "a synthetic fallback outranked the native coordinate protocol"
    );

    t.advance(b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07plain", 300);
    assert_eq!(
        t.command_blocks().back().unwrap().prompt_click,
        PromptClickTransport::Disabled,
        "a shell that stopped advertising support inherited the previous prompt"
    );
    assert!(t.prompt_click_plan(3, 2).is_none());
}

#[test]
fn every_ghostty_cl_spelling_enables_the_conservative_line_transport() {
    for option in ["cl=line", "cl=m", "cl=v", "cl=w"] {
        let mut t = term(20, 3);
        let marker = format!("\x1b]133;A;{option}\x07$ \x1b]133;B\x07abc");
        t.advance(marker.as_bytes(), 100);
        assert_eq!(
            t.command_blocks().back().unwrap().prompt_click,
            PromptClickTransport::Line,
            "OSC 133 {option} was not recognized"
        );
        assert_eq!(t.prompt_click_plan(3, 0).unwrap().target, 1);
    }
}

#[test]
fn duplicate_osc_133_a_at_the_same_point_preserves_and_upgrades_click_support() {
    let mut fish_40 = term(20, 3);
    fish_40.advance(
        b"\x1b]133;A;cl=line\x07\x1b]133;A\x07$ \x1b]133;B\x07abc",
        100,
    );
    assert_eq!(fish_40.command_blocks().len(), 1);
    assert_eq!(
        fish_40.command_blocks().back().unwrap().prompt_click,
        PromptClickTransport::Line
    );

    let mut fish_41 = term(20, 3);
    fish_41.advance(
        b"\x1b]133;A;cl=line\x07\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07abc",
        100,
    );
    assert_eq!(fish_41.command_blocks().len(), 1);
    assert_eq!(
        fish_41.command_blocks().back().unwrap().prompt_click,
        PromptClickTransport::ClickEventsAbsolute
    );
}

#[test]
fn prompt_click_plans_character_steps_and_clamps_the_same_row_prompt() {
    let mut t = term(20, 3);
    t.advance(
        b"\x1b]133;A;cl=line;mt=click-v1\x07$ \x1b]133;B\x07abcdefghij\x1b[4D",
        100,
    );

    assert_eq!(
        t.prompt_click_plan(4, 0),
        Some(PromptClickPlan {
            current: 6,
            target: 2,
            transport: PromptClickTransport::Metalterm,
            event_cell: (4, 0),
        })
    );
    assert_eq!(t.prompt_click_plan(0, 0).unwrap().target, 0);
    assert_eq!(t.prompt_click_plan(19, 0).unwrap().target, 10);
}

#[test]
fn prompt_click_counts_soft_wraps_wide_glyphs_and_explicit_spaces_once() {
    let mut wrapped = term(5, 3);
    wrapped.advance(
        "\x1b]133;A;cl=line\x07$ \x1b]133;B\x07ab 日x".as_bytes(),
        100,
    );
    let plan = wrapped.prompt_click_plan(2, 1).unwrap();
    assert_eq!(plan.current, 5);
    assert_eq!(
        plan.target, 4,
        "the wide trail counted as another character"
    );

    let mut hard = term(10, 3);
    hard.advance(b"\x1b]133;A;cl=line\x07$ \x1b]133;B\x07abc\r\ndef", 100);
    assert!(
        hard.prompt_click_plan(1, 0).is_none(),
        "a hard newline was treated as a continuation of one editable line"
    );
}

#[test]
fn native_prompt_click_events_cross_hard_lines_and_encode_relative_rows() {
    let mut absolute = term(10, 4);
    absolute.advance(
        b"\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07abc\r\ndef\r\nghi",
        100,
    );
    assert_eq!(
        absolute.prompt_click_plan(2, 2),
        Some(PromptClickPlan {
            current: 0,
            target: 0,
            transport: PromptClickTransport::ClickEventsAbsolute,
            event_cell: (2, 2),
        }),
        "the shell-authoritative click was rejected by a hard line"
    );

    let mut relative = term(10, 4);
    relative.advance(
        b"header\r\n\x1b]133;A;click_events=2\x07$ \x1b]133;B\x07x\r\ny",
        100,
    );
    assert_eq!(
        relative.prompt_click_plan(4, 2),
        Some(PromptClickPlan {
            current: 0,
            target: 0,
            transport: PromptClickTransport::ClickEventsRelative,
            event_cell: (4, 1),
        })
    );
    assert!(
        relative.prompt_click_plan(4, 0).is_none(),
        "a click above the current prompt was reported to the shell"
    );

    let mut offscreen_prompt = term(5, 2);
    offscreen_prompt.advance(
        b"\x1b]133;A;click_events=2\x07$ \x1b]133;B\x07a\r\nb\r\nc",
        100,
    );
    assert_eq!(
        offscreen_prompt.prompt_click_plan(1, 1).unwrap().event_cell,
        (1, 2),
        "relative y was measured from the viewport instead of the prompt start"
    );

    let mut mid_row_prompt = term(20, 2);
    mid_row_prompt.advance(b"old \x1b]133;A;click_events=1\x07$ \x1b]133;B\x07abc", 100);
    assert!(
        mid_row_prompt.prompt_click_plan(2, 0).is_none(),
        "text before a mid-row prompt was reported as part of the prompt"
    );
    assert!(mid_row_prompt.prompt_click_plan(4, 0).is_some());

    let mut synthetic_mid_row = term(20, 2);
    synthetic_mid_row.advance(b"old \x1b]133;A;cl=line\x07$ \x1b]133;B\x07abc", 100);
    assert!(synthetic_mid_row.prompt_click_plan(2, 0).is_none());
    assert_eq!(
        synthetic_mid_row.prompt_click_plan(4, 0).unwrap().target,
        0,
        "the visible prompt prefix no longer clamped to the input start"
    );
}

#[test]
fn synthetic_prompt_click_fails_closed_on_control_character_notation() {
    let mut t = term(20, 3);
    t.advance(
        b"\x1b]133;A;cl=line;mt=click-v1\x07$ \x1b]133;B\x07a^Ib",
        100,
    );
    assert!(
        t.prompt_click_plan(6, 0).is_none(),
        "two rendered cells for one possible control character produced an unsafe delta"
    );
    assert!(
        t.prompt_click_plan(4, 0).is_none(),
        "a click between the two rendered halves produced an unsafe delta"
    );

    let mut native = term(20, 3);
    native.advance(b"\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07a^Ib", 100);
    assert!(
        native.prompt_click_plan(6, 0).is_some(),
        "a shell-authoritative click was unnecessarily rejected"
    );

    let mut wrapped = term(4, 3);
    wrapped.advance(
        b"\x1b]133;A;cl=line;mt=click-v1\x07$ \x1b]133;B\x07a^Ib",
        100,
    );
    assert!(
        wrapped.prompt_click_plan(2, 1).is_none(),
        "caret notation split by a soft wrap escaped the ambiguity guard"
    );
}

#[test]
fn prompt_click_preserves_shell_character_offsets_for_combining_and_zwj_clusters() {
    let mut combining = term(20, 3);
    combining.apply_metalterm_profile();
    combining.advance(
        "\x1b]133;A;cl=line\x07$ \x1b]133;B\x07e\u{301}x".as_bytes(),
        100,
    );
    assert_eq!(combining.prompt_click_plan(3, 0).unwrap().target, 2);

    let mut zwj = term(20, 3);
    zwj.apply_metalterm_profile();
    zwj.advance("\x1b]133;A;cl=line\x07$ \x1b]133;B\x07👨‍👩‍👧‍👦x".as_bytes(), 100);
    assert_eq!(
        zwj.prompt_click_plan(4, 0).unwrap().target,
        "👨‍👩‍👧‍👦".chars().count()
    );
}

#[test]
fn prompt_click_fails_closed_outside_the_live_primary_input() {
    let mut before_b = term(20, 3);
    before_b.advance(b"\x1b]133;A;cl=line\x07$ ", 100);
    assert!(before_b.prompt_click_plan(3, 0).is_none());

    let mut t = term(20, 3);
    t.advance(b"\x1b]133;A;cl=line\x07$ \x1b]133;B\x07abc", 100);
    t.advance(b"\x1b]133;C\x07", 110);
    assert!(t.prompt_click_plan(3, 0).is_none());

    let mut alternate = term(20, 3);
    alternate.advance(b"\x1b]133;A;cl=line\x07$ \x1b]133;B\x07abc", 100);
    alternate.advance(b"\x1b[?1049h", 110);
    assert!(alternate.prompt_click_plan(3, 0).is_none());

    let mut scrolled = term(20, 3);
    scrolled.advance(
        b"old1\r\nold2\r\nold3\r\n\x1b]133;A;cl=line\x07$ \x1b]133;B\x07abc",
        100,
    );
    assert_eq!(scrolled.state.screen.scroll_view(1), 1);
    assert!(
        scrolled.prompt_click_plan(3, 2).is_none(),
        "a historical viewport accepted a live-input click"
    );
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
fn a_completed_command_block_stops_before_the_empty_marker_row() {
    let mut t = term(20, 4);
    t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n", 100);
    t.advance(b"\x1b]133;C\x07result\r\n\x1b]133;D;0\x07", 200);

    assert_ne!(t.row_semantic(0).block, 0, "the command row was lost");
    assert_ne!(t.row_semantic(1).block, 0, "the result row was lost");
    assert_eq!(
        t.row_semantic(2),
        RowSemantic::default(),
        "the empty row after the result still belongs to the command block"
    );
}

#[test]
fn a_completed_command_block_keeps_unterminated_output() {
    let mut t = term(20, 3);
    t.advance(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n", 100);
    t.advance(b"\x1b]133;C\x07result\x1b]133;D;0\x07", 200);

    assert_ne!(
        t.row_semantic(1).block,
        0,
        "a result without a trailing newline lost its final row"
    );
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
    assert_eq!(t.completion(), None, "D without C became a completion");
    assert_eq!(t.semantic_phase(), SemanticPhase::Prompt);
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
    // Scrolling moves content; it does not change it, so it must preserve timestamps.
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
    assert_eq!(t.state.mouse.mode(1000), Some(true));
    feed(&mut t, "\x1bc"); // RIS
    assert!(!t.state.bracketed_paste);
    assert_eq!(t.state.mouse.mode(1000), Some(false));
}

#[test]
fn ris_clears_progress_and_semantic_completion_with_an_explicit_reset_edge() {
    let mut t = term(20, 5);
    feed(
        &mut t,
        "\x1b]9;4;1;65\x07\x1b]133;C\x07work\x1b]133;D;1\x07",
    );
    assert!(t.progress_report().is_some());
    assert!(t.completion().is_some());
    let progress_revision = t.progress_revision();
    let reset_revision = t.reset_revision();

    feed(&mut t, "\x1bc");

    assert_eq!(t.progress_report(), None);
    assert_eq!(t.progress_revision(), progress_revision.wrapping_add(1));
    assert_eq!(t.reset_revision(), reset_revision.wrapping_add(1));
    assert_eq!(t.semantic_phase(), SemanticPhase::Unknown);
    assert_eq!(t.completion(), None);
}

/// A stale DECSC save surviving RIS would let a later `ESC 8` resurrect the exact
/// cursor position (and SGR state) `reset` was supposed to leave behind.
#[test]
fn ris_clears_the_saved_dec_cursor_too() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[5;5H\x1b7"); // move, then DECSC-save that position
    feed(&mut t, "\x1bc"); // RIS
    feed(&mut t, "\x1b8"); // DECRC: must land on the post-reset home, not (4, 4)
    assert_eq!(
        t.cursor(),
        (0, 0),
        "ESC 8 after RIS restored a pre-reset cursor"
    );
}

#[test]
fn decstr_preserves_the_saved_dec_cursor() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31m\x1b[3;3H\x1b7\x1b[0m\x1b[H\x1b[!p\x1b8X");
    let cell = t.cell(2, 2).expect("DECSTR discarded the saved position");
    assert_eq!(cell.ch, 'X');
    assert_eq!(cell.fg, t.state.ansi[1]);
}

#[test]
fn resize_remaps_a_parked_saved_cursor_with_the_primary_reflow() {
    let mut t = term(2, 3);
    feed(&mut t, "1A2B\x1b7\x1b[H");
    t.resize(5, 3);
    feed(&mut t, "\x1b8");
    assert_eq!(t.cursor(), (4, 0));
    assert!(!t.state.wrap_pending);
}

#[test]
fn decstr_soft_resets_modes_without_clearing_the_screen() {
    let mut t = term(20, 5);
    feed(&mut t, "hello\x1b[?1000h");
    feed(&mut t, "\x1b[!p"); // DECSTR
    assert_eq!(t.state.mouse.mode(1000), Some(false));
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
    assert_eq!(
        t.state.col, 9,
        "and the custom stop at 0-based 9 is the next one"
    );
}

/// A single `HTS` adds one stop; it must not disturb the every-8 grid everywhere
/// else the way `TBC 3` does — plain `Tab` past the custom stop still has to land on
/// the next multiple of 8, not the right margin.
#[test]
fn hts_does_not_erase_the_default_grid_elsewhere() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[5G\x1bH"); // HTS at col 5 (1-based) = 0-based index 4
    feed(&mut t, "\x1b[11G\t"); // col 11 (1-based) = index 10, plain Tab
    assert_eq!(
        t.state.col, 16,
        "the default grid must still apply past the HTS stop"
    );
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
    assert_eq!(
        t.state.col, 8,
        "the cleared custom stop is gone; the default at 8 stands"
    );

    let mut t = term(40, 5);
    feed(&mut t, "\x1b[9G\x1b[0g"); // sit on the *default* stop at 0-based 8 and clear it
    feed(&mut t, "\x1b[1G\x1b[I");
    assert_eq!(
        t.state.col, 16,
        "a cleared default stop is gone too — tab on to 16"
    );
}

/// `TBC 3` — unlike `TBC 0` above — clears every column at once, the power-on grid
/// included, leaving a tab nowhere to go but the right margin.
#[test]
fn tbc_3_clears_every_stop_including_the_default_grid() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[3g"); // TBC Ps=3: clear every stop, no HTS ever run
    feed(&mut t, "\x1b[5G\x1b[I"); // col 5 (1-based) = index 4, CHT once
    assert_eq!(
        t.state.col, 39,
        "TBC 3 must leave no stops — straight to the right margin"
    );
}

#[test]
fn cbt_without_a_custom_stop_uses_the_default_grid_backwards() {
    let mut t = term(40, 5);
    feed(&mut t, "\x1b[20G\x1b[Z"); // col 20 (1-based) = 0-based 19; back-tab once
    assert_eq!(
        t.state.col, 16,
        "0-based col 16 is the default stop below 19"
    );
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
    assert_eq!(
        t.state.col, 24,
        "the grown region arrived carrying the default grid"
    );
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
    assert_eq!(
        t.cell(1, 0).unwrap().ch,
        'q',
        "ESC(B must restore literal ASCII"
    );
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
    assert_eq!(
        t.cell(1, 0).unwrap().ch,
        'q',
        "SI must invoke G0, which is still ASCII"
    );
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

#[path = "tests/alternate_dcs.rs"]
mod alternate_dcs;
#[path = "tests/cursor_keyboard.rs"]
mod cursor_keyboard;
#[path = "tests/modes.rs"]
mod modes;
#[path = "tests/osc.rs"]
mod osc;
