#![cfg(test)]

use super::*;

// --- bare ?47 ---

#[test]
fn bare_47_enters_and_restores_the_primary_buffer() {
    let mut t = term(20, 5);
    feed(&mut t, "hello");
    feed(&mut t, "\x1b[?47h");
    assert!(
        t.state.alternate_active(),
        "?47 alone must enter the alt screen"
    );
    feed(&mut t, "\x1b[?47l");
    assert_eq!(
        t.cell(0, 0).unwrap().ch,
        'h',
        "leaving ?47 must restore the primary screen"
    );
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
    assert_eq!(
        line(&t, 0),
        "",
        "1047 reset did not clear the alternate buffer"
    );
}

#[test]
fn mode_1049_clears_a_legacy_alternate_buffer_on_entry() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?47hlegacy\x1b[?47l\x1b[?1049h");
    assert_eq!(
        line(&t, 0),
        "",
        "1049 reused uncleared legacy alternate content"
    );
}

#[test]
fn mode_1049_restores_cursor_and_rendition() {
    let mut t = term(20, 5);
    feed(
        &mut t,
        "\x1b[31m\x1b[3;4H\x1b[?1049h\x1b[32m\x1b[2;7H\x1b[?1049lX",
    );
    let cell = t
        .cell(3, 2)
        .expect("1049 did not restore the primary cursor");
    assert_eq!(cell.ch, 'X');
    assert_eq!(
        cell.fg, t.state.ansi[1],
        "1049 did not restore the saved SGR pen"
    );
}

#[test]
fn mode_1049_restores_complete_primary_cursor_state() {
    let mut t = term(4, 6);
    feed(
        &mut t,
        "\x1b[2;5r\x1b[?6h\x1b(B\x1b)0\x0eabcd\x1b[?1049h\
         \x1b[?6l\x1b(B\x1b)B\x0f\x1b[?1049l",
    );
    assert!(t.state.origin_mode);
    assert!(t.state.wrap_pending);
    assert!(!t.state.g0_is_dec_graphics);
    assert!(t.state.g1_is_dec_graphics);
    assert!(t.state.shifted_out);
    assert_eq!(t.cursor(), (3, 1));
}

#[test]
fn primary_and_alternate_have_persistent_independent_dec_save_slots() {
    let mut t = term(12, 6);
    feed(
        &mut t,
        "\x1b[2;2H\x1b7\x1b[?1047h\x1b[4;4H\x1b7\x1b[?1047l\x1b8P",
    );
    assert_eq!(t.cell(1, 1).unwrap().ch, 'P');

    feed(&mut t, "\x1b[?1047h\x1b8A");
    assert_eq!(t.cell(3, 3).unwrap().ch, 'A');
}

#[test]
fn mode_1049_overwrites_the_primary_dec_slot_with_its_entry_state() {
    let mut t = term(12, 6);
    feed(
        &mut t,
        "\x1b[2;2H\x1b7\x1b[3;3H\x1b[?1049h\x1b[4;4H\x1b7\x1b[?1049l\x1b8X",
    );
    assert_eq!(t.cell(2, 2).unwrap().ch, 'X');
    assert_ne!(t.cell(1, 1).map(|cell| cell.ch), Some('X'));
}

#[test]
fn mode_1049_keeps_the_alternate_dec_slot_while_clearing_its_grid() {
    let mut t = term(12, 6);
    feed(
        &mut t,
        "\x1b[?1047h\x1b[4;4H\x1b7\x1b[?1047l\x1b[?1049h\x1b8X",
    );
    assert_eq!(t.cell(3, 3).unwrap().ch, 'X');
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
        assert_eq!(
            reply,
            format!("\x1bP1$r{expect}m\x1b\\"),
            "readback of {set:?}"
        );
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
    assert_eq!(
        t.cell(0, 0).unwrap().ch,
        'o',
        "payload leaked onto the screen"
    );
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
