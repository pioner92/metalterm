#![cfg(test)]

use super::*;

// --- IRM (CSI 4 h / CSI 4 l) ---

/// Insert mode. `smir`/`rmir` come free with `use=xterm-256color`, so our terminfo
/// entry has always promised this: text printed under it shifts the tail of the line
/// right instead of overwriting it.
#[test]
fn insert_mode_shifts_the_rest_of_the_line_right() {
    let mut t = term(10, 3);
    feed(&mut t, "abcd\r\x1b[4hXY");
    assert_eq!(line(&t, 0), "XYabcd");
    assert_eq!(
        t.cursor(),
        (2, 0),
        "the cursor still advances by what it wrote"
    );
}

#[test]
fn replace_mode_is_the_default_and_rmir_returns_to_it() {
    let mut t = term(10, 3);
    feed(&mut t, "abcd\rX");
    assert_eq!(
        line(&t, 0),
        "Xbcd",
        "output must overwrite until IRM is set"
    );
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
    assert_eq!(
        t.cell(2, 0).unwrap().ch,
        'a',
        "the tail moved one column, not two"
    );
}

/// The insert happens inside the row: what runs off the right edge is dropped, not
/// wrapped onto the next line.
#[test]
fn insert_mode_pushes_the_tail_off_the_right_edge() {
    let mut t = term(5, 3);
    feed(&mut t, "abcde\r\x1b[4hX");
    assert_eq!(line(&t, 0), "Xabcd");
    assert_eq!(
        line(&t, 1),
        "",
        "insert mode must not spill onto the next row"
    );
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
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[4;1$y"
    );
    t.state.reply.clear();
    feed(&mut t, "\x1b[4l\x1b[4$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[4;2$y"
    );
}

/// SRM (12) is not implemented, and an unimplemented ANSI mode still has to answer
/// "not recognized" rather than guessing.
#[test]
fn ansi_decrqm_reports_a_mode_we_do_not_implement_as_zero() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[12$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[12;0$y"
    );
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
    assert_eq!(
        t.state.reply, b"\x1b[?997;2n",
        "light once the shell set light"
    );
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

#[test]
fn standalone_constructor_reports_grapheme_clustering_reset_before_input() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?2027$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2027;2$y",
        "pinned Ghostty constructs the reusable terminal with mode 2027 reset"
    );
}

#[test]
fn explicit_grapheme_profile_and_program_set_reset_are_reported() {
    let mut t = term(20, 5);
    t.apply_metalterm_profile();
    feed(&mut t, "\x1b[?2027$p");
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2027;1$y",
        "the explicit product profile enables clustering without parser setup"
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
    assert_eq!(
        String::from_utf8(t.state.reply.clone()).unwrap(),
        "\x1b[?2027;1$y"
    );
}

#[test]
fn standalone_and_product_profiles_have_distinct_grapheme_widths() {
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let mut t = term(20, 5);
    feed(&mut t, family);
    assert_eq!(
        t.cursor().0,
        8,
        "standalone constructor stays per-codepoint"
    );

    let mut t = term(20, 5);
    t.apply_metalterm_profile();
    feed(&mut t, family);
    assert_eq!(t.cursor().0, 2, "product profile clusters the family emoji");
}

#[test]
fn ris_restores_each_profile_while_decstr_preserves_the_live_2027_choice() {
    let mut standalone = term(20, 5);
    feed(&mut standalone, "\x1b[?2027h\x1bc\x1b[?2027$p");
    assert_eq!(standalone.state.reply, b"\x1b[?2027;2$y");

    let mut product = term(20, 5);
    product.apply_metalterm_profile();
    feed(&mut product, "\x1b[?2027l\x1bc\x1b[?2027$p");
    assert_eq!(product.state.reply, b"\x1b[?2027;1$y");

    let mut soft = term(20, 5);
    feed(&mut soft, "\x1b[?2027h\x1b[!p\x1b[?2027$p");
    assert_eq!(soft.state.reply, b"\x1b[?2027;1$y");
    soft.state.reply.clear();
    feed(&mut soft, "\x1b[?2027l\x1b[!p\x1b[?2027$p");
    assert_eq!(soft.state.reply, b"\x1b[?2027;2$y");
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
        (
            line(&t, 0),
            t.cursor(),
            t.cell(0, 0).unwrap().fg,
            t.cell(3, 0).unwrap().fg,
        )
    };
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[31mab");
    // The resets, the title stack, the size reports that need no query, and the
    // notification arms — interleaved with the drawing rather than bracketing it.
    feed(
        &mut t,
        "\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\",
    );
    feed(&mut t, "\x1b[22;0t\x1b[23;0t\x1b[21t\x1b[19t");
    feed(
        &mut t,
        "\x1b]9;a build finished\x07\x1b]777;notify;mt;done\x1b\\",
    );
    feed(&mut t, "\x1b[32mcd");
    assert_eq!(
        (
            line(&t, 0),
            t.cursor(),
            t.cell(0, 0).unwrap().fg,
            t.cell(3, 0).unwrap().fg
        ),
        plain,
        "one of this session's sequences reached the screen"
    );
    assert_eq!(
        t.state.reply, b"",
        "none of them answers unasked — `21 t` least of all"
    );
    // The two that *do* leave state leave it where the shell can see it and the
    // screen cannot, which is the seam this whole group is built on.
    assert!(
        t.state.notification.is_some(),
        "the notification arm was reached at all"
    );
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
    assert!(
        !t.state.synchronized_output(),
        "the late `l` changes nothing"
    );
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

/// A window event ends the bracket even when the grid dimensions are unchanged. This is a
/// presentation boundary rather than a parser reset: the content and cursor still follow the
/// ordinary resize path, but a child cannot leave future frames held after the host has redrawn.
#[test]
fn every_resize_closes_synchronized_output_and_reports_it_reset() {
    for (name, cols, rows) in [("same-size", 20, 5), ("reflow", 13, 3)] {
        let mut t = term(20, 5);
        feed(&mut t, "\x1b[?2026h\x1b[?2026h");
        t.resize(cols, rows);
        assert!(
            !t.state.synchronized_output(),
            "{name}: resize left the synchronized-output block open"
        );
        feed(&mut t, "\x1b[?2026$p");
        assert_eq!(
            String::from_utf8(t.state.reply.clone()).unwrap(),
            "\x1b[?2026;2$y",
            "{name}: DECRQM did not expose the resize-forced reset"
        );

        t.state.reply.clear();
        feed(&mut t, "\x1b[?2026l\x1b[?2026l");
        t.resize(cols, rows);
        assert!(
            !t.state.synchronized_output(),
            "{name}: repeated reset changed the disabled state"
        );
    }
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

/// Herdr 0.8's outer-terminal setup as one parser contract, rather than a collection of
/// individually-green mode tests. Unsupported 1015 is intentionally harmless because
/// crossterm enables SGR 1006 after it. The Kitty assertion deliberately covers only
/// Metalterm's supported subset: Herdr requests flags 1, 2 and 4, while Metalterm accepts
/// flag 1 and does not claim key-release or alternate-key support it cannot emit.
#[test]
fn herdr_outer_terminal_setup_enables_supported_modes_without_overclaiming_kitty_flags() {
    let mut t = term(80, 24);
    feed(
        &mut t,
        "\x1b[?1049h\x1b[?1000;1002;1003;1015;1006h\x1b[?2004h\x1b[?1004h\
         \x1b[?2031h\x1b[>7u\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[?996n\x1b[?2026h",
    );

    assert_eq!(t.state.mouse.mode(1000), Some(true));
    assert_eq!(t.state.mouse.mode(1002), Some(true));
    assert_eq!(t.state.mouse.mode(1003), Some(true));
    assert_eq!(
        t.state.mouse.mode(1006),
        Some(true),
        "1006 must win over ignored 1015"
    );
    assert!(t.state.bracketed_paste);
    assert_eq!(t.state.focus_report(true), Some(&b"\x1b[I"[..]));
    assert_eq!(t.state.color_scheme_report(), Some(&b"\x1b[?997;1n"[..]));
    assert!(t.state.synchronized_output());
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        1,
        "unsupported event-type and alternate-key flags must not be falsely accepted"
    );
    let replies = String::from_utf8_lossy(&t.state.reply);
    assert!(
        replies.contains("\x1b]10;rgb:"),
        "no foreground reply: {replies:?}"
    );
    assert!(
        replies.contains("\x1b]11;rgb:"),
        "no background reply: {replies:?}"
    );
    assert!(
        replies.contains("\x1b[?997;1n"),
        "no theme reply: {replies:?}"
    );
}

/// Defect Q2-a: DECSTR used to clear LNM, which the specification does not list among
/// its effects. RIS still clears it — `ris_clears_insert_focus_and_newline_mode` below is
/// the guard for that half, and the pair is the point.
#[test]
fn a_soft_reset_keeps_newline_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[20h\x1b[!p");
    assert!(
        t.state.newline_mode(),
        "DECSTR must leave LNM as it found it"
    );
    feed(&mut t, "\x1b[1;1Hq\nz");
    assert_eq!(
        line(&t, 1),
        "z",
        "and the mode must still act: LF carries the carriage"
    );
}

#[test]
fn ris_clears_insert_focus_and_newline_mode() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[4h\x1b[20h\x1b[?1004h\x1b[?1007h\x1b[?2026h");
    feed(&mut t, "\x1bc"); // RIS
    assert_eq!(t.state.focus_report(true), None);
    assert!(
        !t.state.synchronized_output(),
        "RIS must release the screen"
    );
    feed(&mut t, "abcd\rX");
    assert_eq!(line(&t, 0), "Xbcd", "RIS must leave insert mode");
    feed(&mut t, "\r\nq\nz");
    assert_eq!(line(&t, 2), " z", "RIS must leave newline mode");
}
