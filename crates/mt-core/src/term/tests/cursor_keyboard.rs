#![cfg(test)]

use super::*;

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
    assert_eq!(
        line(&t, 2),
        "X",
        "row 1 under DECOM is the region's first row"
    );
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
    assert_eq!(
        t.cursor(),
        (0, 4),
        "CUP past the region stops at its bottom"
    );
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
    assert_eq!(
        t.cursor(),
        (0, 4),
        "under DECOM CNL stops at the region's bottom"
    );
    feed(&mut t, "\x1b[99F");
    assert_eq!(
        t.cursor(),
        (0, 2),
        "under DECOM CPL stops at the region's top"
    );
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
    assert_eq!(
        t.cursor(),
        (0, 0),
        "without DECOM home is the page's top-left"
    );
    feed(&mut t, "\x1b[?6h\x1b[4;6H\x1b[2;4r");
    assert_eq!(
        t.cursor(),
        (0, 1),
        "under DECOM home is the region's top-left"
    );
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

#[test]
fn saved_cursor_restores_every_supported_pen_field() {
    let mut t = term(20, 5);
    feed(
        &mut t,
        "\x1b[1;2;3;4:3;5;7;8;9;53;38;2;10;20;30;48;2;40;50;60;58;2;70;80;90m",
    );
    let expected = t.state.pen;
    feed(&mut t, "\x1b7\x1b[0m\x1b8");
    assert_eq!(t.state.pen, expected);
}

#[test]
fn esc_and_csi_restore_origin_pending_wrap_and_charset_state() {
    for (save, restore) in [("\x1b7", "\x1b8"), ("\x1b[s", "\x1b[u")] {
        let mut t = term(4, 6);
        feed(
            &mut t,
            &format!(
                "\x1b[2;5r\x1b[?6h\x1b(B\x1b)0\x0eabcd{save}\
                 \x1b[?6l\x1b(B\x1b)B\x0f\x1b[H{restore}"
            ),
        );
        assert!(t.state.origin_mode, "{save:?} lost DECOM");
        assert!(t.state.wrap_pending, "{save:?} lost pending wrap");
        assert!(!t.state.g0_is_dec_graphics, "{save:?} changed G0");
        assert!(t.state.g1_is_dec_graphics, "{save:?} lost G1");
        assert!(t.state.shifted_out, "{save:?} lost GL invocation");
        assert_eq!(t.cursor(), (3, 1), "{save:?} lost the cursor");

        feed(&mut t, "q");
        assert_eq!(
            t.cell(0, 2).unwrap().ch,
            '\u{2500}',
            "{save:?} did not apply restored wrap + G1"
        );
    }
}

#[test]
fn saved_cursor_does_not_include_shape_visibility_or_autowrap_mode() {
    let mut t = term(8, 4);
    feed(
        &mut t,
        "\x1b[6 q\x1b[?25l\x1b[?7h\x1b7\x1b[1 q\x1b[?25h\x1b[?7l\x1b8",
    );
    assert_eq!(t.state.cursor_shape, Some(CursorShape::Block));
    assert_eq!(t.state.cursor_blink, Some(true));
    assert!(t.state.cursor_visible);
    assert!(!t.state.autowrap);
}

#[test]
fn restore_without_a_save_uses_the_constructor_default_slot() {
    let mut t = term(4, 6);
    feed(&mut t, "\x1b[31m\x1b[2;5r\x1b[?6h\x1b(0\x1b)0\x0eabcd\x1b8");
    assert_eq!(t.cursor(), (0, 0));
    assert!(!t.state.origin_mode);
    assert!(!t.state.wrap_pending);
    assert!(!t.state.g0_is_dec_graphics);
    assert!(!t.state.g1_is_dec_graphics);
    assert!(!t.state.shifted_out);
    feed(&mut t, "q");
    let cell = t.cell(0, 0).unwrap();
    assert_eq!(cell.ch, 'q');
    assert_eq!(cell.fg, t.state.theme.fg);
}

#[test]
fn restore_keeps_the_saved_absolute_row_after_margins_change() {
    let mut t = term(12, 6);
    feed(
        &mut t,
        "\x1b[2;5r\x1b[?6h\x1b[2;3H\x1b7\x1b[?6l\x1b[4;6r\x1b8",
    );
    assert!(t.state.origin_mode);
    assert_eq!(t.cursor(), (2, 2));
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

#[test]
fn private_1048_has_truthful_decrqm_lifecycle() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[?1048$p");
    assert_eq!(reply(&mut t), "\x1b[?1048;2$y");
    feed(&mut t, "\x1b[?1048h\x1b[?1048$p");
    assert_eq!(reply(&mut t), "\x1b[?1048;1$y");
    feed(&mut t, "\x1b[?1048l\x1b[?1048$p");
    assert_eq!(reply(&mut t), "\x1b[?1048;2$y");

    feed(&mut t, "\x1b7\x1b[s\x1b[?1048$p");
    assert_eq!(
        reply(&mut t),
        "\x1b[?1048;2$y",
        "generic cursor saves must not set the 1048 mode bit"
    );
    feed(&mut t, "\x1b[?1048h\x1b8\x1b[u\x1b[?1048$p");
    assert_eq!(
        reply(&mut t),
        "\x1b[?1048;1$y",
        "generic cursor restores must not reset the 1048 mode bit"
    );
    feed(&mut t, "\x1b[!p\x1b[?1048$p");
    assert_eq!(reply(&mut t), "\x1b[?1048;2$y");
}

/// `1049` is "save the cursor *and* switch", and the cursor it restores on the way
/// back is the one from before the switch — which is what a program relies on when
/// it exits and expects the shell prompt to still be where it left it.
#[test]
fn private_1049_restores_the_cursor_it_switched_away_from() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[3;7H\x1b[?1049h");
    assert_eq!(
        t.cursor(),
        (0, 0),
        "the alternate screen starts at its home"
    );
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
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        1,
        "bare = replaces"
    );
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

/// Two bits of the five need something this terminal cannot reach — key *release*
/// events and a plain text key that
/// arrives at the key encoder rather than at the input method — so they are refused
/// rather than accepted and dropped. Same honesty as DA1 declining sixel.
#[test]
fn kitty_flags_this_terminal_cannot_honour_are_refused() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>31u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        kitty::SUPPORTED,
        "a program asking for all five is told which three it got"
    );
    assert_eq!(
        kitty::SUPPORTED,
        21,
        "1 | 4 | 16 — see the constant for each omission"
    );
    feed(&mut t, "\x1b[=6;2u");
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        kitty::SUPPORTED,
        "the unsupported bits do not sneak in through a union either"
    );
}

#[test]
fn kitty_alternate_keys_are_negotiated_and_restored() {
    let mut t = term(20, 5);
    feed(&mut t, "\x1b[>5u\x1b[?u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 5);
    assert_eq!(t.state.reply, b"\x1b[?5u");
    feed(&mut t, "\x1b[>1u\x1b[<u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 5);
    feed(&mut t, "\x1b[=4;3u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 1);
    feed(&mut t, "\x1b[=4;2u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 5);
    feed(&mut t, "\x1b[<u");
    assert_eq!(t.state.keyboard_protocol().kitty_flags(), 0);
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
    const {
        assert!(
            KITTY_KEYBOARD_ADVERTISED,
            "the const is what makes the answer true; it names the encoder that honours it"
        );
    }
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
    assert_eq!(
        t.state.keyboard_protocol().kitty_flags(),
        0,
        "RIS clears all"
    );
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
    feed(
        &mut t,
        "\x1b[31mab\x1b[?u\x1b[>1u\x1b[<u\x1b[=9;2u\x1b[>4;2mcd",
    );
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
