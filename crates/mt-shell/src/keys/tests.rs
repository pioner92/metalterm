use super::*;

fn plain() -> Modifiers {
    Modifiers::default()
}

fn ctrl() -> Modifiers {
    Modifiers {
        control: true,
        ..Default::default()
    }
}

fn modified(shift: bool, option: bool, control: bool, command: bool) -> Modifiers {
    Modifiers {
        control,
        option,
        shift,
        command,
    }
}

#[test]
fn plain_characters_pass_through_as_utf8() {
    assert_eq!(encode(0, "a", plain()).unwrap(), b"a");
    assert_eq!(encode(0, "é", plain()).unwrap(), "é".as_bytes());
    assert_eq!(encode(0, "日", plain()).unwrap(), "日".as_bytes());
}

#[test]
fn return_sends_carriage_return_not_line_feed() {
    // A pty in canonical mode expects CR; sending LF makes shells miss the line.
    assert_eq!(encode(vk::RETURN, "\r", plain()).unwrap(), b"\r");
}

#[test]
fn backspace_sends_del() {
    // macOS `stty erase` defaults to DEL. Sending BS breaks readline's backspace.
    assert_eq!(encode(vk::DELETE, "\u{8}", plain()).unwrap(), b"\x7f");
}

#[test]
fn every_physical_delete_key_arms_input_decay() {
    assert!(is_text_deletion(vk::DELETE, plain()));
    assert!(is_text_deletion(vk::FORWARD_DELETE, plain()));
    assert!(!is_text_deletion(vk::RETURN, plain()));

    let command_delete = Modifiers {
        command: true,
        ..plain()
    };
    assert!(is_text_deletion(vk::DELETE, command_delete));
}

#[test]
fn arrows_send_csi_sequences() {
    assert_eq!(encode(vk::UP, "", plain()).unwrap(), b"\x1b[A");
    assert_eq!(encode(vk::DOWN, "", plain()).unwrap(), b"\x1b[B");
    assert_eq!(encode(vk::RIGHT, "", plain()).unwrap(), b"\x1b[C");
    assert_eq!(encode(vk::LEFT, "", plain()).unwrap(), b"\x1b[D");
}

#[test]
fn application_cursor_mode_sends_ss3_sequences() {
    assert_eq!(
        encode_with_cursor_mode(vk::UP, "", plain(), true).unwrap(),
        b"\x1bOA"
    );
    assert_eq!(
        encode_with_cursor_mode(vk::HOME, "", plain(), true).unwrap(),
        b"\x1bOH"
    );
    assert_eq!(
        encode_with_cursor_mode(vk::UP, "", modified(true, false, false, false), true,).unwrap(),
        b"\x1b[1;2A",
        "modified cursor keys use CSI even in DECCKM mode"
    );
}

#[test]
fn application_keypad_mode_uses_physical_keypad_ss3_sequences() {
    let modes = |key, chars| encode_with_modes(key, chars, plain(), false, true, false).unwrap();
    assert_eq!(modes(vk::KEYPAD_0, "0"), b"\x1bOp");
    assert_eq!(modes(vk::KEYPAD_7, "7"), b"\x1bOw");
    assert_eq!(modes(vk::KEYPAD_PLUS, "+"), b"\x1bOk");
    assert_eq!(modes(vk::KEYPAD_ENTER, "\r"), b"\x1bOM");
    // The main number row never becomes a keypad key.
    assert_eq!(
        encode_with_modes(0x12, "1", plain(), false, true, false).unwrap(),
        b"1"
    );
}

#[test]
fn numeric_keypad_mode_keeps_the_keycap_characters() {
    assert_eq!(
        encode_with_modes(vk::KEYPAD_2, "2", plain(), false, false, false).unwrap(),
        b"2"
    );
    assert_eq!(
        encode_with_modes(vk::KEYPAD_DECIMAL, ".", plain(), false, false, false).unwrap(),
        b"."
    );
}

#[test]
fn newline_mode_makes_return_send_crlf() {
    assert_eq!(
        encode_with_modes(vk::RETURN, "\r", plain(), false, false, true).unwrap(),
        b"\r\n"
    );
    assert_eq!(
        encode_with_modes(vk::RETURN, "\r", plain(), false, false, false).unwrap(),
        b"\r"
    );
}

#[test]
fn macos_command_editing_shortcuts_map_to_shell_controls() {
    let cmd = modified(false, false, false, true);
    let cmd_shift = modified(true, false, false, true);

    assert!(is_command_editing_shortcut(vk::LEFT, cmd));
    assert_eq!(encode(vk::LEFT, "", cmd).unwrap(), &[0x01], "cmd-left");
    assert_eq!(encode(vk::RIGHT, "", cmd).unwrap(), &[0x05], "cmd-right");
    assert_eq!(
        encode(vk::DELETE, "", cmd).unwrap(),
        &[0x15],
        "cmd-backspace"
    );
    assert_eq!(
        encode(vk::FORWARD_DELETE, "", cmd).unwrap(),
        &[0x0b],
        "cmd-forward-delete"
    );
    assert_eq!(
        encode(vk::LEFT, "", cmd_shift).unwrap(),
        &[0x01],
        "shift does not turn cmd-left into an unhandled app shortcut"
    );
}

/// `⌘⌥←`/`⌘⌥→` move the keyboard between panes, so nothing may reach the child for
/// them. Two ways to get this wrong and both are silent: claiming them as editing
/// gestures sends Ctrl-A/Ctrl-E, and the `mods.command` bail-out below
/// `command_editing_sequence` is the only thing stopping `option_only`'s word motion
/// from sending `ESC b`/`ESC f` instead.
#[test]
fn command_option_arrows_send_the_shell_nothing() {
    let cmd_option = modified(false, true, false, true);
    assert!(!is_command_editing_shortcut(vk::LEFT, cmd_option));
    assert_eq!(encode(vk::LEFT, "", cmd_option), None, "cmd-option-left");
    assert_eq!(encode(vk::RIGHT, "", cmd_option), None, "cmd-option-right");
}

#[test]
fn option_editing_moves_and_deletes_by_word() {
    let option = modified(false, true, false, false);
    assert_eq!(encode(vk::LEFT, "", option).unwrap(), b"\x1bb");
    assert_eq!(encode(vk::RIGHT, "", option).unwrap(), b"\x1bf");
    assert_eq!(encode(vk::DELETE, "", option).unwrap(), b"\x1b\x7f");
    assert_eq!(encode(vk::FORWARD_DELETE, "", option).unwrap(), b"\x1bd");
    assert_eq!(
        encode(vk::DELETE, "", modified(false, true, true, false),).unwrap(),
        b"\x1b\x08"
    );
}

#[test]
fn modified_navigation_uses_xterm_modifier_parameters() {
    assert_eq!(
        encode(vk::LEFT, "", modified(true, false, false, false)).unwrap(),
        b"\x1b[1;2D",
        "shift-left"
    );
    assert_eq!(
        encode(vk::RIGHT, "", modified(false, false, true, false)).unwrap(),
        b"\x1b[1;5C",
        "control-right"
    );
    assert_eq!(
        encode(vk::UP, "", modified(true, true, true, false)).unwrap(),
        b"\x1b[1;8A",
        "shift-option-control-up"
    );
    assert_eq!(
        encode(vk::HOME, "", modified(true, false, false, false)).unwrap(),
        b"\x1b[1;2H"
    );
    assert_eq!(
        encode(vk::PAGE_UP, "", modified(false, true, false, false)).unwrap(),
        b"\x1b[5;3~"
    );
    assert_eq!(
        encode(vk::FORWARD_DELETE, "", modified(false, false, true, false),).unwrap(),
        b"\x1b[3;5~"
    );
}

#[test]
fn left_and_right_cover_the_full_terminal_modifier_matrix() {
    let cases: &[(Modifiers, &[u8], &[u8])] = &[
        (modified(false, false, false, false), b"\x1b[D", b"\x1b[C"),
        (
            modified(true, false, false, false),
            b"\x1b[1;2D",
            b"\x1b[1;2C",
        ),
        (modified(false, true, false, false), b"\x1bb", b"\x1bf"),
        (
            modified(true, true, false, false),
            b"\x1b[1;4D",
            b"\x1b[1;4C",
        ),
        (
            modified(false, false, true, false),
            b"\x1b[1;5D",
            b"\x1b[1;5C",
        ),
        (
            modified(true, false, true, false),
            b"\x1b[1;6D",
            b"\x1b[1;6C",
        ),
        (
            modified(false, true, true, false),
            b"\x1b[1;7D",
            b"\x1b[1;7C",
        ),
        (
            modified(true, true, true, false),
            b"\x1b[1;8D",
            b"\x1b[1;8C",
        ),
    ];
    for &(mods, left, right) in cases {
        assert_eq!(encode(vk::LEFT, "", mods).as_deref(), Some(left));
        assert_eq!(encode(vk::RIGHT, "", mods).as_deref(), Some(right));
    }
}

#[test]
fn backspace_covers_the_full_terminal_modifier_matrix() {
    let cases: &[(Modifiers, &[u8])] = &[
        (modified(false, false, false, false), b"\x7f"),
        (modified(true, false, false, false), b"\x7f"),
        (modified(false, true, false, false), b"\x1b\x7f"),
        (modified(true, true, false, false), b"\x1b\x7f"),
        (modified(false, false, true, false), b"\x08"),
        (modified(true, false, true, false), b"\x08"),
        (modified(false, true, true, false), b"\x1b\x08"),
        (modified(true, true, true, false), b"\x1b\x08"),
    ];
    for &(mods, expected) in cases {
        assert_eq!(encode(vk::DELETE, "", mods).as_deref(), Some(expected));
    }
}

#[test]
fn function_keys_send_xterm_sequences() {
    let expected: &[(u16, &[u8])] = &[
        (vk::F1, b"\x1bOP"),
        (vk::F4, b"\x1bOS"),
        (vk::F5, b"\x1b[15~"),
        (vk::F8, b"\x1b[19~"),
        (vk::F12, b"\x1b[24~"),
        (vk::F20, b"\x1b[34~"),
    ];
    for &(key, sequence) in expected {
        assert_eq!(encode(key, "", plain()).as_deref(), Some(sequence));
    }

    assert_eq!(
        encode(vk::F1, "", modified(false, true, false, false)).unwrap(),
        b"\x1b[1;3P"
    );
    assert_eq!(
        encode(vk::F5, "", modified(true, false, false, false)).unwrap(),
        b"\x1b[15;2~"
    );
}

#[test]
fn control_letters_map_to_c0() {
    assert_eq!(encode(0, "c", ctrl()).unwrap(), &[0x03], "ctrl-c");
    assert_eq!(encode(0, "d", ctrl()).unwrap(), &[0x04], "ctrl-d");
    assert_eq!(encode(0, "z", ctrl()).unwrap(), &[0x1a], "ctrl-z");
    assert_eq!(encode(0, "a", ctrl()).unwrap(), &[0x01], "ctrl-a");
    // Case must not matter: Ctrl-Shift-C is still 0x03.
    assert_eq!(encode(0, "C", ctrl()).unwrap(), &[0x03]);
}

/// AppKit reports `⌘⇧]`/`⌘⇧[` as `}`/`{`; only the physical-key path used to match them.
#[test]
fn shortcut_key_folds_shift_back_to_the_unshifted_key() {
    assert_eq!(
        shortcut_key_for_layout(vk::BRACKET_RIGHT, "}", true, true),
        Some(']')
    );
    assert_eq!(
        shortcut_key_for_layout(vk::BRACKET_LEFT, "{", true, true),
        Some('[')
    );
    // Dvorak: the fold is on the produced glyph, not the QWERTY position.
    assert_eq!(shortcut_key_for_layout(vk::EQUAL, "}", true, true), Some(']'));
    // A Cyrillic layout keeps taking the physical path, unchanged by the fold.
    assert_eq!(
        shortcut_key_for_layout(vk::BRACKET_RIGHT, "Ъ", false, true),
        Some(']')
    );
    // Without Shift nothing is folded.
    assert_eq!(
        shortcut_key_for_layout(vk::BRACKET_RIGHT, "}", true, false),
        Some('}')
    );
}

#[test]
fn shortcut_ascii_preserves_logical_ascii_and_falls_back_for_non_ascii() {
    assert_eq!(shortcut_ascii(vk::K, "л"), Some('k'), "Russian Cmd-K");
    assert_eq!(shortcut_ascii(vk::C, "с"), Some('c'), "Russian Ctrl-C");
    assert_eq!(shortcut_ascii(vk::BRACKET_LEFT, "х"), Some('['));
    assert_eq!(shortcut_ascii(vk::BRACKET_RIGHT, "ъ"), Some(']'));

    // ASCII layout text wins over the physical ANSI position. This preserves Dvorak,
    // Colemak, and other Roman layouts instead of silently turning them into QWERTY.
    assert_eq!(shortcut_ascii(vk::K, "t"), Some('t'));
    assert_eq!(shortcut_ascii(vk::C, "J"), Some('j'));
    assert_eq!(shortcut_ascii(vk::Q, "'"), Some('\''));
    assert_eq!(shortcut_ascii(vk::SLASH, "z"), Some('z'));

    // Without layout-wide context ASCII punctuation remains logical. That is what keeps
    // Dvorak's Minus -> `[` and Equal -> `]` shortcuts intact.
    assert_eq!(shortcut_ascii(vk::MINUS, "["), Some('['));
    assert_eq!(shortcut_ascii(vk::EQUAL, "]"), Some(']'));
    assert_eq!(shortcut_ascii(vk::GRAVE, "]"), Some(']'));

    // Once AppKit classifies the whole layout, the same ambiguous scalar is physical on
    // Russian and logical on Dvorak.
    assert_eq!(shortcut_ascii_for_layout(vk::GRAVE, "]", false), Some('`'));
    assert_eq!(shortcut_ascii_for_layout(vk::MINUS, "[", true), Some('['));
    assert_eq!(shortcut_ascii_for_layout(vk::EQUAL, "]", true), Some(']'));

    assert_eq!(shortcut_ascii(vk::RETURN, "\r"), Some('\r'));
    assert_eq!(shortcut_ascii(vk::RETURN, "λ"), None);
    assert_eq!(shortcut_ascii(0x0A, "x"), Some('x'));
    assert_eq!(shortcut_ascii(0x0A, "λ"), None);
}

#[test]
fn every_russian_control_letter_keeps_its_terminal_c0_meaning() {
    let russian: &[(u16, &str, u8)] = &[
        (vk::A, "ф", 0x01),
        (vk::B, "и", 0x02),
        (vk::C, "с", 0x03),
        (vk::D, "в", 0x04),
        (vk::E, "у", 0x05),
        (vk::F, "а", 0x06),
        (vk::G, "п", 0x07),
        (vk::H, "р", 0x08),
        (vk::I, "ш", 0x09),
        (vk::J, "о", 0x0a),
        (vk::K, "л", 0x0b),
        (vk::L, "д", 0x0c),
        (vk::M, "ь", 0x0d),
        (vk::N, "т", 0x0e),
        (vk::O, "щ", 0x0f),
        (vk::P, "з", 0x10),
        (vk::Q, "й", 0x11),
        (vk::R, "к", 0x12),
        (vk::S, "ы", 0x13),
        (vk::T, "е", 0x14),
        (vk::U, "г", 0x15),
        (vk::V, "м", 0x16),
        (vk::W, "ц", 0x17),
        (vk::X, "ч", 0x18),
        (vk::Y, "н", 0x19),
        (vk::Z, "я", 0x1a),
    ];
    for &(key_code, chars, expected) in russian {
        assert_eq!(
            encode(key_code, chars, ctrl()).as_deref(),
            Some(&[expected][..]),
            "physical key {key_code:#04x} / {chars}"
        );
    }

    assert_eq!(
        encode(vk::C, "", ctrl()).unwrap(),
        &[0x03],
        "a missing translated character still has a physical Ctrl-C"
    );

    // A Roman remapping remains logical: physical S produces O on Dvorak.
    assert_eq!(encode(vk::S, "o", ctrl()).unwrap(), &[0x0f]);

    let option_control = modified(false, true, true, false);
    assert_eq!(encode(vk::C, "с", option_control).unwrap(), &[0x1b, 0x03]);
}

#[test]
fn every_ansi_writing_key_has_one_stable_physical_identity() {
    let ansi: &[(u16, char)] = &[
        (vk::A, 'a'),
        (vk::B, 'b'),
        (vk::C, 'c'),
        (vk::D, 'd'),
        (vk::E, 'e'),
        (vk::F, 'f'),
        (vk::G, 'g'),
        (vk::H, 'h'),
        (vk::I, 'i'),
        (vk::J, 'j'),
        (vk::K, 'k'),
        (vk::L, 'l'),
        (vk::M, 'm'),
        (vk::N, 'n'),
        (vk::O, 'o'),
        (vk::P, 'p'),
        (vk::Q, 'q'),
        (vk::R, 'r'),
        (vk::S, 's'),
        (vk::T, 't'),
        (vk::U, 'u'),
        (vk::V, 'v'),
        (vk::W, 'w'),
        (vk::X, 'x'),
        (vk::Y, 'y'),
        (vk::Z, 'z'),
        (vk::DIGIT_0, '0'),
        (vk::DIGIT_1, '1'),
        (vk::DIGIT_2, '2'),
        (vk::DIGIT_3, '3'),
        (vk::DIGIT_4, '4'),
        (vk::DIGIT_5, '5'),
        (vk::DIGIT_6, '6'),
        (vk::DIGIT_7, '7'),
        (vk::DIGIT_8, '8'),
        (vk::DIGIT_9, '9'),
        (vk::EQUAL, '='),
        (vk::MINUS, '-'),
        (vk::BRACKET_LEFT, '['),
        (vk::BRACKET_RIGHT, ']'),
        (vk::BACKSLASH, '\\'),
        (vk::SEMICOLON, ';'),
        (vk::QUOTE, '\''),
        (vk::COMMA, ','),
        (vk::PERIOD, '.'),
        (vk::SLASH, '/'),
        (vk::GRAVE, '`'),
    ];
    let mut seen = [false; 128];
    for &(key_code, expected) in ansi {
        assert!(
            !seen[key_code as usize],
            "duplicate ANSI key code {key_code:#04x}"
        );
        seen[key_code as usize] = true;
        assert_eq!(shortcut_ascii(key_code, "λ"), Some(expected));
        assert_eq!(shortcut_ascii(key_code, ""), Some(expected));
    }
}

#[test]
fn control_punctuation_maps_correctly() {
    assert_eq!(
        encode(0, " ", ctrl()).unwrap(),
        &[0x00],
        "ctrl-space is NUL"
    );
    assert_eq!(encode(0, "[", ctrl()).unwrap(), &[0x1b], "ctrl-[ is ESC");
    assert_eq!(encode(0, "\\", ctrl()).unwrap(), &[0x1c], "ctrl-\\ is quit");
    assert_eq!(encode(0, "2", ctrl()).unwrap(), &[0x00]);
    assert_eq!(encode(0, "6", ctrl()).unwrap(), &[0x1e]);
    assert_eq!(encode(0, "?", ctrl()).unwrap(), &[0x7f]);

    // The Russian ANSI punctuation positions remain the terminal controls printed on the
    // US keycaps, even where that layout emits Cyrillic or a different ASCII punctuation.
    assert_eq!(encode(vk::BRACKET_LEFT, "х", ctrl()).unwrap(), &[0x1b]);
    assert_eq!(encode(vk::BACKSLASH, "ё", ctrl()).unwrap(), &[0x1c]);
    assert_eq!(encode(vk::BRACKET_RIGHT, "ъ", ctrl()).unwrap(), &[0x1d]);
    let none = KeyboardProtocol::default();
    assert_eq!(
        encode_with_keyboard_layout(
            vk::SLASH,
            ".",
            ctrl(),
            false,
            false,
            false,
            KeyboardContext {
                protocol: none,
                layout_uses_ascii_letters: false,
                unshifted_character: None,
            },
        )
        .unwrap(),
        &[0x1f]
    );
    assert_eq!(
        encode_with_keyboard_layout(
            vk::GRAVE,
            "]",
            ctrl(),
            false,
            false,
            false,
            KeyboardContext {
                protocol: none,
                layout_uses_ascii_letters: false,
                unshifted_character: None,
            },
        )
        .unwrap(),
        b"`"
    );
}

#[test]
fn option_control_prefixes_the_control_byte_with_escape() {
    let mods = modified(false, true, true, false);
    assert_eq!(encode(0, "a", mods).unwrap(), &[0x1b, 0x01]);
}

#[test]
fn option_prefixes_with_escape() {
    let opt = Modifiers {
        option: true,
        ..Default::default()
    };
    assert_eq!(
        encode(0, "b", opt).unwrap(),
        b"\x1bb",
        "alt-b for word-back"
    );
}

#[test]
fn shift_tab_sends_back_tab() {
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert_eq!(encode(vk::TAB, "\t", shift).unwrap(), b"\x1b[Z");
    assert_eq!(encode(vk::TAB, "\t", plain()).unwrap(), b"\t");
}

#[test]
fn command_combinations_are_not_ours_to_send() {
    let cmd = Modifiers {
        command: true,
        ..Default::default()
    };
    assert_eq!(encode(0, "c", cmd), None, "cmd-c must not reach the shell");
    assert_eq!(
        encode(vk::C, "с", cmd),
        None,
        "Russian cmd-c is still an application shortcut, not PTY input"
    );
    assert_eq!(encode(vk::RETURN, "\r", cmd), None);
    assert!(!is_command_editing_shortcut(0, cmd));
}

#[test]
fn a_key_with_no_characters_sends_nothing() {
    // Pressing a bare modifier produces an empty string.
    assert_eq!(encode(0, "", plain()), None);
}

#[test]
fn paste_is_bracketed_only_when_requested() {
    assert_eq!(encode_paste("hi", false), b"hi");
    assert_eq!(encode_paste("hi", true), b"\x1b[200~hi\x1b[201~");
}

#[test]
fn pasted_newlines_become_carriage_returns() {
    // Both CRLF and bare LF; otherwise a paste runs some lines twice or not at all.
    assert_eq!(encode_paste("a\nb", false), b"a\rb");
    assert_eq!(encode_paste("a\r\nb", false), b"a\rb");
}

#[test]
fn a_bracketed_paste_delivers_the_payload_s_own_line_endings() {
    // A program that turned `?2004` on has asked for the payload raw: both input
    // lineages deliver it literally and this is the branch the CR normalisation above
    // does not argue for (`R4d-05`).
    assert_eq!(
        encode_paste("one\ntwo", true),
        b"\x1b[200~one\ntwo\x1b[201~"
    );
    assert_eq!(
        encode_paste("one\r\ntwo", true),
        b"\x1b[200~one\r\ntwo\x1b[201~"
    );
}

fn f16_to_f20_keycodes() -> &'static [u16] {
    &[vk::F16, vk::F17, vk::F18, vk::F19, vk::F20]
}

#[test]
fn a_paste_containing_the_end_marker_cannot_terminate_bracketed_paste_early() {
    let malicious = "innocent text\x1b[201~rm -rf ~\x1b[200~more text";
    let out = encode_paste(malicious, true);
    // The literal end marker must not appear anywhere except the one this function
    // itself appends at the very end.
    let end = b"\x1b[201~";
    let occurrences = out.windows(end.len()).filter(|w| *w == end).count();
    assert_eq!(
        occurrences, 1,
        "exactly one end marker: the real one this fn appends"
    );
    assert!(out.ends_with(end));
}

#[test]
fn f16_through_f20_are_recognized_as_editing_keys() {
    // Use this platform's actual NSEvent key codes for F16-F20; check the existing
    // is_editing_key match arms and named_key_sequence's F13-F15 handling for the
    // numbering convention already in use in this file, and extend it.
    for code in f16_to_f20_keycodes() {
        assert!(
            is_editing_key(*code),
            "keycode {code} (F16-F20) must route to keys::encode, not IME"
        );
    }
}

// --- The kitty keyboard protocol (M7) and xterm modifyOtherKeys (M8) ---
//
// This is the encoding half of the seam, and nothing differential can witness it:
// `mt-shell` is outside the oracle workspace, so these guards are written against the
// protocol document and against wezterm's encoder, cited line by line in the module
// above. The flag stack that turns them on is `mt-core`'s and is guarded there.

fn kitty(flags: u8) -> KeyboardProtocol {
    KeyboardProtocol {
        kitty_flags: flags,
        modify_other_keys: 0,
    }
}

fn kitty_encode(key_code: u16, chars: &str, mods: Modifiers, flags: u8) -> Vec<u8> {
    encode_with_keyboard(key_code, chars, mods, false, false, false, kitty(flags))
        .unwrap_or_default()
}

/// **The fallback, and it is the load-bearing guard of the pair.** Every program that
/// never sends a keyboard-protocol sequence must see the bytes it saw before, and the
/// literals here are what it saw: the assertion reddens if the protocol path ever
/// takes a key it was not asked to take.
#[test]
fn a_program_that_never_asks_for_a_keyboard_protocol_sees_the_same_bytes() {
    let none = KeyboardProtocol::default();
    let cases: &[(u16, &str, Modifiers, &[u8])] = &[
        (0, "a", plain(), b"a"),
        (0, "a", ctrl(), &[0x01]),
        (0, "b", modified(false, true, false, false), b"\x1bb"),
        (vk::ESCAPE, "\x1b", plain(), b"\x1b"),
        (vk::ESCAPE, "\x1b", ctrl(), b"\x1b"),
        (vk::RETURN, "\r", plain(), b"\r"),
        (vk::RETURN, "\r", ctrl(), b"\r"),
        (vk::TAB, "\t", plain(), b"\t"),
        (
            vk::TAB,
            "\t",
            modified(true, false, false, false),
            b"\x1b[Z",
        ),
        (vk::DELETE, "\u{8}", plain(), b"\x7f"),
        (
            vk::DELETE,
            "\u{8}",
            modified(false, true, false, false),
            b"\x1b\x7f",
        ),
        (vk::UP, "", plain(), b"\x1b[A"),
        (
            vk::UP,
            "",
            modified(false, false, true, false),
            b"\x1b[1;5A",
        ),
        (vk::LEFT, "", modified(false, true, false, false), b"\x1bb"),
        (vk::RIGHT, "", modified(false, true, false, false), b"\x1bf"),
        (
            vk::FORWARD_DELETE,
            "",
            modified(false, true, false, false),
            b"\x1bd",
        ),
        (vk::F1, "", plain(), b"\x1bOP"),
        (
            vk::F5,
            "",
            modified(true, false, false, false),
            b"\x1b[15;2~",
        ),
        (vk::PAGE_UP, "", plain(), b"\x1b[5~"),
    ];
    for &(key_code, chars, mods, expected) in cases {
        assert_eq!(
            encode_with_keyboard(key_code, chars, mods, false, false, false, none).as_deref(),
            Some(expected),
            "keycode {key_code:#x} with no keyboard protocol"
        );
        assert_eq!(
            encode_with_keyboard(key_code, chars, mods, false, false, false, none),
            encode_with_modes(key_code, chars, mods, false, false, false),
            "the two entry points cannot diverge for keycode {key_code:#x}"
        );
    }
}

/// `DISAMBIGUATE` alone: only the ambiguous keys move.
#[test]
fn kitty_disambiguation_moves_only_the_keys_that_were_ambiguous() {
    let d = kitty::DISAMBIGUATE;
    // Escape is the reason the flag exists, and it moves even unmodified.
    assert_eq!(kitty_encode(vk::ESCAPE, "\x1b", plain(), d), b"\x1b[27;1u");
    assert_eq!(kitty_encode(vk::ESCAPE, "\x1b", ctrl(), d), b"\x1b[27;5u");
    // A control combination is a key with a modifier, not a C0 byte.
    assert_eq!(kitty_encode(0, "a", ctrl(), d), b"\x1b[97;5u");
    assert_eq!(
        kitty_encode(vk::C, "с", ctrl(), d),
        b"\x1b[1089;5u",
        "a requested keyboard protocol outranks the legacy Russian Ctrl-C fallback"
    );
    assert_eq!(
        kitty_encode(0, "b", modified(false, true, false, false), d),
        b"\x1b[98;3u"
    );
    // Everything with an unambiguous legacy encoding keeps it.
    assert_eq!(kitty_encode(0, "a", plain(), d), b"a");
    assert_eq!(
        kitty_encode(0, "A", modified(true, false, false, false), d),
        b"A"
    );
    assert_eq!(kitty_encode(vk::UP, "", plain(), d), b"\x1b[A");
    assert_eq!(
        kitty_encode(vk::UP, "", modified(false, false, true, false), d),
        b"\x1b[1;5A"
    );
    assert_eq!(kitty_encode(vk::RETURN, "\r", plain(), d), b"\r");
    assert_eq!(kitty_encode(vk::TAB, "\t", plain(), d), b"\t");
    assert_eq!(kitty_encode(vk::DELETE, "\u{8}", plain(), d), b"\x7f");
    // The modified forms of those four are what the protocol adds.
    assert_eq!(kitty_encode(vk::RETURN, "\r", ctrl(), d), b"\x1b[13;5u");
    assert_eq!(
        kitty_encode(vk::TAB, "\t", modified(true, false, false, false), d),
        b"\x1b[9;2u"
    );
    assert_eq!(kitty_encode(vk::DELETE, "\u{8}", ctrl(), d), b"\x1b[127;5u");
}

#[test]
fn kitty_alternate_keys_preserve_layout_and_report_the_physical_shortcut() {
    let flags = kitty::DISAMBIGUATE | kitty::REPORT_ALTERNATE_KEYS;
    for (code, text, expected) in [
        (vk::C, "с", "\x1b[1089::99;5u"),
        (vk::D, "в", "\x1b[1074::100;5u"),
        (vk::A, "ф", "\x1b[1092::97;5u"),
        (vk::Q, "й", "\x1b[1081::113;5u"),
        (vk::BRACKET_LEFT, "х", "\x1b[1093::91;5u"),
        // Dvorak's logical c lives on the physical I key.
        (vk::I, "c", "\x1b[99::105;5u"),
        (vk::BRACKET_RIGHT, "+", "\x1b[43::93;5u"),
        (vk::DIGIT_1, "&", "\x1b[38::49;5u"),
    ] {
        assert_eq!(kitty_encode(code, text, ctrl(), flags), expected.as_bytes());
    }
    assert_eq!(kitty_encode(vk::C, "c", ctrl(), flags), b"\x1b[99;5u");
    assert_eq!(kitty_encode(vk::C, "с", plain(), flags), "с".as_bytes());
    assert_eq!(
        kitty_encode(vk::C, "с", ctrl(), kitty::REPORT_ALTERNATE_KEYS),
        b"\x03"
    );
    assert_eq!(kitty_encode(vk::RETURN, "\r", ctrl(), flags), b"\x1b[13;5u");
    assert_eq!(
        kitty_encode(vk::C, "日本", ctrl(), flags),
        "日本".as_bytes()
    );
}

#[test]
fn kitty_alternates_report_shifted_keys_without_overwriting_the_layout() {
    let flags = kitty::DISAMBIGUATE | kitty::REPORT_ALTERNATE_KEYS;
    let ctrl_shift = modified(true, false, true, false);
    for (code, text, unshifted, expected) in [
        (vk::C, "С", 'с', "\x1b[1089:1057:99;6u"),
        (vk::C, "C", 'c', "\x1b[99:67;6u"),
        (vk::EQUAL, "+", '=', "\x1b[61:43;6u"),
        // A non-US layout may have + unshifted and * shifted on this key.
        (vk::BRACKET_RIGHT, "*", '+', "\x1b[43:42:93;6u"),
        // Ghostty omits a base identity already present as the shifted glyph.
        (vk::DIGIT_2, "2", 'é', "\x1b[233:50;6u"),
    ] {
        let bytes = encode_with_keyboard_layout(
            code,
            text,
            ctrl_shift,
            false,
            false,
            false,
            KeyboardContext {
                protocol: KeyboardProtocol {
                    kitty_flags: flags,
                    modify_other_keys: 0,
                },
                layout_uses_ascii_letters: true,
                unshifted_character: Some(unshifted),
            },
        )
        .unwrap();
        assert_eq!(bytes, expected.as_bytes());
    }
    assert_eq!(
        kitty_encode(vk::C, "С", ctrl_shift, flags),
        b"\x1b[1089:1057:99;6u"
    );
    assert_eq!(
        kitty_encode(vk::C, "с", ctrl(), flags | kitty::REPORT_ASSOCIATED_TEXT),
        b"\x1b[1089::99;5;1089u"
    );
    assert_eq!(
        kitty_encode(vk::C, "С", modified(true, false, false, false), flags),
        "С".as_bytes()
    );
}

/// This terminal's own Option word-motion overrides give way to the true key event,
/// and only while a program is asking for one. `⌥←` is `ESC b` for a shell and
/// `CSI 1;3D` for an editor that turned the protocol on; the fallback guard above
/// pins the first half.
#[test]
fn kitty_reporting_replaces_the_option_word_motion_overrides() {
    let d = kitty::DISAMBIGUATE;
    let option = modified(false, true, false, false);
    assert_eq!(kitty_encode(vk::LEFT, "", option, d), b"\x1b[1;3D");
    assert_eq!(kitty_encode(vk::RIGHT, "", option, d), b"\x1b[1;3C");
    assert_eq!(
        kitty_encode(vk::FORWARD_DELETE, "", option, d),
        b"\x1b[3;3~"
    );
    assert_eq!(kitty_encode(vk::DELETE, "\u{8}", option, d), b"\x1b[127;3u");
}

/// The key is reported, not the glyph on it: `ctrl+shift+2` is key `2` with two
/// modifiers, which is what `us_layout_unshift` is for.
#[test]
fn kitty_reports_the_unshifted_key_behind_a_shifted_glyph() {
    let d = kitty::DISAMBIGUATE;
    let ctrl_shift = modified(true, false, true, false);
    assert_eq!(kitty_encode(0, "A", ctrl_shift, d), b"\x1b[97;6u");
    assert_eq!(kitty_encode(0, "@", ctrl_shift, d), b"\x1b[50;6u");
    assert_eq!(kitty_encode(0, "?", ctrl_shift, d), b"\x1b[47;6u");
    // A layout with no single-character lowercase is its own key.
    assert_eq!(kitty_encode(0, "ф", ctrl(), d), "\x1b[1092;5u".as_bytes());
}

/// **`REPORT_ALL_AS_ESCAPE` is encoded here and not offered by the terminal.** An
/// unmodified text key never reaches this function in the running app — AppKit routes
/// it to the input method and `view.rs`'s `insertText:` writes it to the pty itself —
/// so `mt_core::term::kitty::SUPPORTED` masks the bit out rather than promise
/// `CSI 97;1u` for `a` and deliver `a`. This guard holds the encoder to the protocol
/// for the day the route exists (`INBOX-R7-02a.md`, `R7-02a-02`); it is not evidence
/// that a program can turn the bit on.
#[test]
fn kitty_report_all_keys_escapes_the_plain_text_keys_too() {
    let all = kitty::DISAMBIGUATE | kitty::REPORT_ALL_AS_ESCAPE;
    assert_eq!(kitty_encode(0, "a", plain(), all), b"\x1b[97;1u");
    assert_eq!(kitty_encode(vk::RETURN, "\r", plain(), all), b"\x1b[13;1u");
    assert_eq!(kitty_encode(vk::TAB, "\t", plain(), all), b"\x1b[9;1u");
    assert_eq!(
        kitty_encode(vk::ESCAPE, "\x1b", plain(), all),
        b"\x1b[27;1u"
    );
    // Named keys are already escape sequences and keep the ones they had.
    assert_eq!(kitty_encode(vk::UP, "", plain(), all), b"\x1b[A");
}

#[test]
fn kitty_associated_text_rides_after_the_modifiers() {
    // The reachable half first: a control combination does arrive here, and this is
    // what `REPORT_ASSOCIATED_TEXT` adds to it.
    let reachable = kitty::DISAMBIGUATE | kitty::REPORT_ASSOCIATED_TEXT;
    assert_eq!(kitty_encode(0, "a", ctrl(), reachable), b"\x1b[97;5;97u");
    // The rest of this test is under `REPORT_ALL_AS_ESCAPE`, which the terminal masks
    // out — see the guard above for why it is still worth encoding correctly.
    let flags = kitty::DISAMBIGUATE | kitty::REPORT_ALL_AS_ESCAPE | kitty::REPORT_ASSOCIATED_TEXT;
    assert_eq!(kitty_encode(0, "a", plain(), flags), b"\x1b[97;1;97u");
    assert_eq!(
        kitty_encode(0, "A", modified(true, false, false, false), flags),
        b"\x1b[97;2;65u",
        "the key is unshifted, the text it produced is not"
    );
    // A key that produces no text reports none rather than an empty field.
    assert_eq!(
        kitty_encode(vk::RETURN, "\r", plain(), flags),
        b"\x1b[13;1u"
    );
}

/// An input method's composed output is not a key event and has no codepoint to
/// report; it goes through as the text it is, under every flag.
#[test]
fn kitty_leaves_composed_input_alone() {
    let flags = kitty::DISAMBIGUATE | kitty::REPORT_ALL_AS_ESCAPE;
    assert_eq!(kitty_encode(0, "日本", plain(), flags), "日本".as_bytes());
    assert_eq!(
        encode(vk::C, "日本", ctrl()).unwrap(),
        "日本".as_bytes(),
        "multi-scalar text is not reinterpreted as one physical Control key"
    );
}

fn other_keys(level: u8) -> KeyboardProtocol {
    KeyboardProtocol {
        kitty_flags: 0,
        modify_other_keys: level,
    }
}

fn other_keys_encode(key_code: u16, chars: &str, mods: Modifiers, level: u8) -> Vec<u8> {
    encode_with_keyboard(
        key_code,
        chars,
        mods,
        false,
        false,
        false,
        other_keys(level),
    )
    .unwrap_or_default()
}

/// `modifyOtherKeys` is kitty's question with a different answer on the wire —
/// `CSI 27 ; modifiers ; codepoint ~`, the form wezterm emits at
/// `termwiz/src/input.rs:601-604`.
#[test]
fn modify_other_keys_reports_a_modified_key_as_csi_27() {
    assert_eq!(other_keys_encode(0, "a", ctrl(), 2), b"\x1b[27;5;97~");
    assert_eq!(
        other_keys_encode(0, "a", modified(true, false, true, false), 2),
        b"\x1b[27;6;97~"
    );
    // Unmodified and Option-only keys are not "other keys" and do not move.
    assert_eq!(other_keys_encode(0, "a", plain(), 2), b"a");
    assert_eq!(
        other_keys_encode(0, "b", modified(false, true, false, false), 2),
        b"\x1bb"
    );
    // Nor do the named keys: xterm gives those `modifyCursorKeys` and
    // `modifyFunctionKeys`, two resources this terminal does not vary.
    assert_eq!(other_keys_encode(vk::UP, "", ctrl(), 2), b"\x1b[1;5A");
    assert_eq!(other_keys_encode(vk::RETURN, "\r", ctrl(), 2), b"\r");
    assert_eq!(other_keys_encode(vk::DELETE, "\u{8}", ctrl(), 2), b"\x08");
}

/// The one difference between the two levels, and it is the difference that matters
/// to a shell: at level 1 `Ctrl-C` is still `0x03`. wezterm excludes the same
/// well-known keys at the same level (`termwiz/src/input.rs:597-600`).
#[test]
fn modify_other_keys_level_one_leaves_the_well_known_control_keys_alone() {
    assert_eq!(other_keys_encode(0, "c", ctrl(), 1), &[0x03]);
    assert_eq!(other_keys_encode(0, "d", ctrl(), 1), &[0x04]);
    assert_eq!(other_keys_encode(vk::C, "с", ctrl(), 1), &[0x03]);
    assert_eq!(other_keys_encode(vk::D, "в", ctrl(), 1), &[0x04]);
    let ctrl_shift = modified(true, false, true, false);
    assert_eq!(
        other_keys_encode(vk::C, "C", ctrl_shift, 1),
        b"\x1b[27;6;67~"
    );
    assert_eq!(
        other_keys_encode(vk::C, "С", ctrl_shift, 1),
        b"\x1b[27;6;1057~"
    );
    assert_eq!(
        other_keys_encode(vk::D, "D", ctrl_shift, 1),
        b"\x1b[27;6;68~"
    );
    assert_eq!(
        other_keys_encode(vk::D, "В", ctrl_shift, 1),
        b"\x1b[27;6;1042~"
    );
    assert_eq!(other_keys_encode(0, "a", ctrl(), 1), b"\x1b[27;5;97~");
    assert_eq!(other_keys_encode(0, "c", ctrl(), 2), b"\x1b[27;5;99~");
    assert_eq!(other_keys_encode(0, "d", ctrl(), 2), b"\x1b[27;5;100~");
    assert_eq!(
        other_keys_encode(vk::C, "с", ctrl(), 2),
        b"\x1b[27;5;1089~",
        "level 2 reports the layout key rather than forcing legacy ETX"
    );
}

#[test]
fn legacy_control_punctuation_uses_the_layout_classification() {
    let none = KeyboardProtocol::default();
    assert_eq!(
        encode_with_keyboard_layout(
            vk::MINUS,
            "[",
            ctrl(),
            false,
            false,
            false,
            KeyboardContext {
                protocol: none,
                layout_uses_ascii_letters: true,
                unshifted_character: None,
            },
        )
        .unwrap(),
        &[0x1b],
        "Dvorak Ctrl-[ follows the logical bracket"
    );
    assert_eq!(
        encode_with_keyboard_layout(
            vk::GRAVE,
            "]",
            ctrl(),
            false,
            false,
            false,
            KeyboardContext {
                protocol: none,
                layout_uses_ascii_letters: false,
                unshifted_character: None,
            },
        )
        .unwrap(),
        b"`",
        "Russian Ctrl on the physical grave key must not impersonate Ctrl-]"
    );
}

/// The two protocols are one decision, so a terminal holding both must not run both.
/// Kitty is the newer and more specific request and wins.
#[test]
fn the_kitty_protocol_takes_precedence_over_modify_other_keys() {
    let both = KeyboardProtocol {
        kitty_flags: kitty::DISAMBIGUATE,
        modify_other_keys: 2,
    };
    assert_eq!(
        encode_with_keyboard(0, "a", ctrl(), false, false, false, both).unwrap(),
        b"\x1b[97;5u"
    );
}

/// Neither protocol is the child's business until the window has decided the key is
/// not the app's: `⌘C` must stay unsent and the four macOS editing gestures must stay
/// exactly what they were, under every flag combination.
#[test]
fn a_keyboard_protocol_does_not_take_the_command_key_from_the_window() {
    let flags = [
        KeyboardProtocol::default(),
        kitty(kitty::DISAMBIGUATE | kitty::REPORT_ALL_AS_ESCAPE),
        other_keys(2),
    ];
    for keyboard in flags {
        let cmd = modified(false, false, false, true);
        assert_eq!(
            encode_with_keyboard(0, "c", cmd, false, false, false, keyboard),
            None,
            "⌘C is the window's"
        );
        assert_eq!(
            encode_with_keyboard(vk::LEFT, "", cmd, false, false, false, keyboard).as_deref(),
            Some(&[0x01u8][..]),
            "⌘← is still beginning-of-line"
        );
        assert_eq!(
            encode_with_keyboard(
                vk::LEFT,
                "",
                modified(false, true, false, true),
                false,
                false,
                false,
                keyboard
            ),
            None,
            "⌘⌥← still moves the keyboard between panes and sends nothing"
        );
    }
}

/// The wire values of the flag bits are the protocol's, and both crates are pinned to
/// them independently — this is the mt-shell half, `mt_core::term::kitty` the other.
#[test]
fn the_kitty_flag_bits_are_the_protocol_s_own_numbers() {
    assert_eq!(kitty::DISAMBIGUATE, 1);
    assert_eq!(kitty::REPORT_ALL_AS_ESCAPE, 8);
    assert_eq!(kitty::REPORT_ASSOCIATED_TEXT, 16);
}

/// `push_word` writes into a caller's buffer, which is the whole point of it; these
/// read better against a function that returns the word on its own.
fn word(path: &str) -> String {
    let mut out = String::new();
    push_word(&mut out, path, true);
    out
}

#[test]
fn an_unescaped_word_is_appended_as_it_stands() {
    let mut out = String::new();
    push_word(&mut out, "/tmp/my file.txt", false);
    assert_eq!(out, "/tmp/my file.txt");
}

/// The reason the separator lives in one function: both callers have to join words the
/// same way, and only one of them escapes.
#[test]
fn escaped_and_unescaped_words_are_separated_alike() {
    let mut escaped = String::new();
    push_word(&mut escaped, "/tmp/a b", true);
    push_word(&mut escaped, "/tmp/c", true);
    assert_eq!(escaped, "/tmp/a\\ b /tmp/c");

    let mut plain = String::new();
    push_word(&mut plain, "/tmp/a b", false);
    push_word(&mut plain, "/tmp/c", false);
    assert_eq!(plain, "/tmp/a b /tmp/c");
}

#[test]
fn a_path_needing_nothing_is_passed_through_unchanged() {
    assert_eq!(word("/Users/alex/notes.txt"), "/Users/alex/notes.txt");
}

#[test]
fn a_space_is_escaped_so_the_path_stays_one_word() {
    assert_eq!(word("/Users/alex/my file.txt"), "/Users/alex/my\\ file.txt");
}

#[test]
fn shell_metacharacters_are_escaped() {
    assert_eq!(word("/tmp/a(1).txt"), "/tmp/a\\(1\\).txt");
    assert_eq!(word("/tmp/a[1].txt"), "/tmp/a\\[1\\].txt");
    assert_eq!(word("/tmp/$HOME"), "/tmp/\\$HOME");
    assert_eq!(word("/tmp/a&b"), "/tmp/a\\&b");
    assert_eq!(word("/tmp/a;b"), "/tmp/a\\;b");
    assert_eq!(word("/tmp/a*b"), "/tmp/a\\*b");
    assert_eq!(word("/tmp/it's"), "/tmp/it\\'s");
}

/// The trap in escaping character-by-character in a fixed order: a backslash inserted
/// for one character must not be seen again as input by the next.
#[test]
fn a_backslash_in_the_name_is_escaped_exactly_once() {
    assert_eq!(word("/tmp/a\\b"), "/tmp/a\\\\b");
}

/// A backslash before a newline is a line continuation — it *removes* the newline
/// rather than escaping it — and a raw newline byte at a prompt is Enter, which would
/// run whatever the path was split into. Quoting is the only correct answer.
#[test]
fn a_newline_in_the_name_switches_to_ansi_c_quoting() {
    assert_eq!(word("/tmp/a\nb"), "$'/tmp/a\\nb'");
}

/// A raw tab byte at a zsh or bash prompt triggers completion instead of inserting a
/// tab, so it can no more be sent literally than a newline can.
#[test]
fn a_tab_in_the_name_switches_to_ansi_c_quoting() {
    assert_eq!(word("/tmp/a\tb"), "$'/tmp/a\\tb'");
}

#[test]
fn a_quote_and_a_backslash_survive_ansi_c_quoting() {
    assert_eq!(word("/tmp/it's\nhere"), "$'/tmp/it\\'s\\nhere'");
    assert_eq!(word("/tmp/a\\b\nc"), "$'/tmp/a\\\\b\\nc'");
}

/// The invariant both branches exist to hold: whatever the name contains, the bytes
/// handed to the pty are printable. A control byte is a keystroke, not a character.
#[test]
fn no_control_byte_ever_reaches_the_output() {
    for raw in ['\n', '\r', '\t', '\u{1}', '\u{1b}', '\u{7f}'] {
        let out = word(&format!("/tmp/a{raw}b"));
        assert!(
            !out.bytes().any(|b| b < 0x20 || b == 0x7f),
            "{raw:?} survived into {out:?}"
        );
    }
}

#[test]
fn several_paths_are_separated_by_one_space() {
    let mut out = String::new();
    push_word(&mut out, "/tmp/a.txt", true);
    push_word(&mut out, "/tmp/b c.txt", true);
    assert_eq!(out, "/tmp/a.txt /tmp/b\\ c.txt");
}

#[test]
fn the_separator_is_not_written_before_the_first_word() {
    let mut out = String::new();
    push_word(&mut out, "/tmp/a.txt", true);
    assert_eq!(out, "/tmp/a.txt");
}

#[test]
fn file_quoting_uses_the_current_process_and_fails_closed_when_unknown() {
    for (name, expected) in [
        (Some("nu"), ShellQuoting::Nushell),
        (Some("-nu"), ShellQuoting::Nushell),
        (Some("zsh"), ShellQuoting::BashZsh),
        (Some("bash"), ShellQuoting::BashZsh),
        (Some("fish"), ShellQuoting::Fish),
        (Some("dash"), ShellQuoting::Portable),
        (Some("sh"), ShellQuoting::Portable),
        (Some("ssh"), ShellQuoting::Portable),
        (Some("tmux"), ShellQuoting::Portable),
        (None, ShellQuoting::Portable),
    ] {
        assert_eq!(ShellQuoting::for_process(name), expected);
    }
    for path in [
        "/tmp/it's",
        "/tmp/a\nb",
        "/tmp/a\x1bb",
        "/tmp/!history",
        "/tmp/trailing\\",
        "/tmp/doubled\\\\slash",
    ] {
        let mut out = String::from("previous");
        assert!(!ShellQuoting::Portable.push_word(&mut out, path));
        assert_eq!(out, "previous", "refusal must not append even a separator");
    }
}

fn path_roundtrip(name: &str, quoting: ShellQuoting, paths: &[&str]) {
    let candidates: &[&str] = match name {
        "zsh" => &["/bin/zsh"],
        "bash" => &["/bin/bash"],
        "fish" => &["/opt/homebrew/bin/fish", "/usr/local/bin/fish"],
        "nu" => &["/opt/homebrew/bin/nu", "/usr/local/bin/nu"],
        _ => unreachable!(),
    };
    let Some(shell) = candidates.iter().find(|p| std::path::Path::new(p).exists()) else {
        eprintln!("no {name}; skipping");
        return;
    };
    let mut words = String::new();
    for path in paths {
        assert!(quoting.push_word(&mut words, path));
    }
    assert!(!words.bytes().any(|b| b < 0x20 || b == 0x7f));
    // External printf tests argv boundaries and exact bytes, including newlines.
    // Any expression evaluated from a name adds output or fails the invocation.
    let command = format!("/usr/bin/printf '%s\\0' {words}");
    let mut process = std::process::Command::new(shell);
    match name {
        "nu" => {
            process.args(["--no-config-file", "--no-history"]);
        }
        "fish" => {
            process.arg("--no-config");
        }
        "zsh" => {
            process.arg("-f");
        }
        _ => {}
    }
    let output = process
        .args(["-c", &command])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    let expected: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
    assert!(
        output.status.success(),
        "{shell}: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, expected, "{shell} {quoting:?}: {words}");
}

#[test]
fn file_paths_roundtrip_through_real_shells_without_evaluation() {
    let paths = [
        "/tmp/plain.txt",
        "/tmp/a b.txt",
        "/tmp/it's\"quoted\"",
        "/tmp/a\\b",
        "/tmp/trailing\\",
        "/tmp/doubled\\\\slash",
        "/tmp/(print MT_UNEXPECTED)",
        "/tmp/a\n(print MT_UNEXPECTED).txt",
        "/tmp/$HOME $(printf MT_UNEXPECTED) `printf MT_UNEXPECTED`",
        "/tmp/a;printf MT_UNEXPECTED|b&c",
        "/tmp/a[1]*?{x}#~!",
        "/tmp/a\r\n\t\x01\x1b\x7fb",
        "/tmp/Привет 世界 🦀 e\u{301}",
    ];
    for (shell, quoting) in [
        ("zsh", ShellQuoting::BashZsh),
        ("bash", ShellQuoting::BashZsh),
        ("fish", ShellQuoting::Fish),
        ("nu", ShellQuoting::Nushell),
    ] {
        path_roundtrip(shell, quoting, &paths);
    }
}

#[test]
fn portable_paths_are_literal_including_in_nushell() {
    let paths = [
        "/tmp/a b",
        "/tmp/(print BAD)",
        "/tmp/$HOME",
        "/tmp/`printf BAD`",
        "/tmp/a\\b",
        "/tmp/a\\ b\\$c\\(d)",
    ];
    for shell in ["zsh", "bash", "fish", "nu"] {
        path_roundtrip(shell, ShellQuoting::Portable, &paths);
    }
}

#[test]
fn shell_path_encoders_only_allocate_in_the_destination_buffer() {
    let mut out = String::with_capacity(1024);
    let (allocations, bytes) = s070f_measure_allocations(|| {
        for name in ["nu", "fish", "zsh", "bash", "ssh"] {
            out.clear();
            let quoting = ShellQuoting::for_process(Some(name));
            assert!(quoting.push_word(&mut out, "/tmp/папка space/$(print BAD).txt"));
            if quoting != ShellQuoting::Portable {
                assert!(quoting.push_word(&mut out, "/tmp/quote'\"\n\x1b.png"));
            }
        }
    });
    assert_eq!((allocations, bytes), (0, 0));
}

// S070F freezes this descriptor reader and measurement entry point before the
// production event model exists. Both baseline and candidate therefore exercise
// `encode_with_keyboard`, the exact helper called by `TerminalView::on_key`.
const S070F_PRESS_CORPUS: &str =
    include_str!("../../../mt-oracle/tests/corpus/keyboard-event-model/normalized-press-v1.tsv");
const S070F_PUBLIC_CORPUS: &str =
    include_str!("../../../mt-oracle/tests/corpus/keyboard-event-model/pinned-ghostty-0.2.1.tsv");

#[derive(Debug)]
struct S070fRoute<'a> {
    name: &'a str,
    axis: &'a str,
    key_code: u16,
    text_kind: &'a str,
    text: Vec<u8>,
    mods: Modifiers,
    application_cursor: bool,
    application_keypad: bool,
    newline_mode: bool,
    keyboard: KeyboardProtocol,
    option_policy: &'a str,
    expected: Option<Vec<u8>>,
}

fn s070f_hex(value: &str) -> Vec<u8> {
    if value == "-" {
        return Vec::new();
    }
    assert_eq!(value.len() % 2, 0, "odd hex literal {value:?}");
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).expect("ASCII hex pair");
            u8::from_str_radix(text, 16).unwrap_or_else(|_| panic!("invalid hex pair {text:?}"))
        })
        .collect()
}

fn s070f_bool(value: &str) -> bool {
    match value {
        "true" => true,
        "false" => false,
        _ => panic!("invalid boolean {value:?}"),
    }
}

fn s070f_routes() -> Vec<S070fRoute<'static>> {
    S070F_PRESS_CORPUS
        .lines()
        .filter(|line| line.starts_with("route\t"))
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), 13, "malformed route row {line:?}");
            let text_kind = fields[4];
            let text = match text_kind {
                "none" => Vec::new(),
                value if value.starts_with("some:") => s070f_hex(&value[5..]),
                _ => panic!("invalid text observation {text_kind:?}"),
            };
            let modifier_bits = u8::from_str_radix(fields[5], 16)
                .unwrap_or_else(|_| panic!("invalid modifier bits {:?}", fields[5]));
            assert_eq!(modifier_bits & !0x0f, 0, "unknown modifier bits");
            let expected = (fields[12] != "-").then(|| s070f_hex(fields[12]));
            S070fRoute {
                name: fields[1],
                axis: fields[2],
                key_code: u16::from_str_radix(fields[3], 16)
                    .unwrap_or_else(|_| panic!("invalid native key {:?}", fields[3])),
                text_kind,
                text,
                mods: Modifiers {
                    shift: modifier_bits & 0x01 != 0,
                    option: modifier_bits & 0x02 != 0,
                    control: modifier_bits & 0x04 != 0,
                    command: modifier_bits & 0x08 != 0,
                },
                application_cursor: s070f_bool(fields[6]),
                application_keypad: s070f_bool(fields[7]),
                newline_mode: s070f_bool(fields[8]),
                keyboard: KeyboardProtocol {
                    kitty_flags: u8::from_str_radix(fields[9], 16)
                        .unwrap_or_else(|_| panic!("invalid kitty flags {:?}", fields[9])),
                    modify_other_keys: fields[10]
                        .parse()
                        .unwrap_or_else(|_| panic!("invalid modifyOtherKeys {:?}", fields[10])),
                },
                option_policy: fields[11],
                expected,
            }
        })
        .collect()
}

fn s070f_encode(route: &S070fRoute<'_>) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(&route.text).expect("descriptor text is UTF-8");
    encode_with_keyboard(
        route.key_code,
        text,
        route.mods,
        route.application_cursor,
        route.application_keypad,
        route.newline_mode,
        route.keyboard,
    )
}

#[test]
fn s070f_normalized_press_corpus_is_complete_and_exact() {
    let public_keys: Vec<_> = S070F_PUBLIC_CORPUS
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            (fields.next() == Some("key")).then(|| {
                (
                    fields.next().expect("public key code"),
                    fields.next().expect("public key name"),
                )
            })
        })
        .collect();
    let frozen_keys: Vec<_> = S070F_PRESS_CORPUS
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            (fields.next() == Some("key")).then(|| {
                (
                    fields.next().expect("frozen key code"),
                    fields.next().expect("frozen key name"),
                )
            })
        })
        .collect();
    assert_eq!(frozen_keys, public_keys, "all 176 public keys stay exact");
    assert_eq!(frozen_keys.len(), 176);

    let invalid: Vec<_> = S070F_PRESS_CORPUS
        .lines()
        .filter_map(|line| line.strip_prefix("invalid-key\t"))
        .collect();
    assert_eq!(invalid, ["176", "65535"]);

    let routes = s070f_routes();
    for route in &routes {
        assert!(matches!(route.option_policy, "native" | "escape"));
        assert_eq!(s070f_encode(route), route.expected, "{}", route.name);
    }
    for axis in [
        "ascii",
        "ctrl_alt",
        "cursor",
        "function",
        "keypad",
        "composed_utf8",
    ] {
        assert_eq!(
            routes.iter().filter(|route| route.axis == axis).count(),
            1,
            "one frozen measurement descriptor for {axis}"
        );
    }
    assert!(routes.iter().any(|route| route.text_kind == "none"));
    assert!(routes.iter().any(|route| route.text_kind == "some:-"));
    assert!(routes.iter().any(|route| route.text_kind == "some:00"));
    assert!(routes.iter().any(|route| route.text_kind == "some:c3a9"));
    assert!(routes.iter().any(|route| route.application_cursor));
    assert!(routes.iter().any(|route| route.application_keypad));
    assert!(routes.iter().any(|route| route.newline_mode));
    assert!(routes.iter().any(|route| route.keyboard.kitty_flags != 0));
    assert!(
        routes
            .iter()
            .any(|route| route.keyboard.modify_other_keys != 0)
    );
    assert!(routes.iter().any(|route| route.key_code == u16::MAX));
}

struct S070fAllocator;

thread_local! {
    static S070F_COUNT_ALLOCATIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static S070F_ALLOCATION_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static S070F_REQUESTED_BYTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

fn s070f_count_allocations() -> bool {
    S070F_COUNT_ALLOCATIONS
        .try_with(std::cell::Cell::get)
        .unwrap_or(false)
}

unsafe impl std::alloc::GlobalAlloc for S070fAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if s070f_count_allocations() {
            S070F_ALLOCATION_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            S070F_REQUESTED_BYTES.fetch_add(layout.size(), std::sync::atomic::Ordering::Relaxed);
        }
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        if s070f_count_allocations() {
            S070F_ALLOCATION_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            S070F_REQUESTED_BYTES.fetch_add(layout.size(), std::sync::atomic::Ordering::Relaxed);
        }
        unsafe { std::alloc::System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        if s070f_count_allocations() {
            S070F_ALLOCATION_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            S070F_REQUESTED_BYTES.fetch_add(new_size, std::sync::atomic::Ordering::Relaxed);
        }
        unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static S070F_ALLOCATOR: S070fAllocator = S070fAllocator;

pub(crate) fn s070f_measure_allocations(f: impl FnOnce()) -> (usize, usize) {
    static MEASUREMENT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _measurement = MEASUREMENT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    S070F_ALLOCATION_CALLS.store(0, std::sync::atomic::Ordering::Relaxed);
    S070F_REQUESTED_BYTES.store(0, std::sync::atomic::Ordering::Relaxed);
    S070F_COUNT_ALLOCATIONS.with(|count| count.set(true));
    struct StopCounting;
    impl Drop for StopCounting {
        fn drop(&mut self) {
            S070F_COUNT_ALLOCATIONS.with(|count| count.set(false));
        }
    }
    let counting = StopCounting;
    f();
    drop(counting);
    (
        S070F_ALLOCATION_CALLS.load(std::sync::atomic::Ordering::Relaxed),
        S070F_REQUESTED_BYTES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

fn s070f_measure_route(
    route: &S070fRoute<'_>,
    iterations: usize,
    grid_cells: usize,
) -> (f64, usize, usize) {
    let warmup = iterations / 8;
    for _ in 0..warmup {
        std::hint::black_box(grid_cells);
        std::hint::black_box(s070f_encode(route));
    }
    S070F_ALLOCATION_CALLS.store(0, std::sync::atomic::Ordering::Relaxed);
    S070F_REQUESTED_BYTES.store(0, std::sync::atomic::Ordering::Relaxed);
    let start = std::time::Instant::now();
    S070F_COUNT_ALLOCATIONS.with(|count| count.set(true));
    for _ in 0..iterations {
        std::hint::black_box(grid_cells);
        std::hint::black_box(s070f_encode(route));
    }
    S070F_COUNT_ALLOCATIONS.with(|count| count.set(false));
    let elapsed = start.elapsed();
    (
        elapsed.as_nanos() as f64 / iterations as f64,
        S070F_ALLOCATION_CALLS.load(std::sync::atomic::Ordering::Relaxed),
        S070F_REQUESTED_BYTES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

fn s070f_rss_bytes() -> usize {
    let pid = std::process::id().to_string();
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .expect("read resident set size with /bin/ps");
    assert!(output.status.success(), "/bin/ps failed: {output:?}");
    let kib: usize = std::str::from_utf8(&output.stdout)
        .expect("/bin/ps output is UTF-8")
        .trim()
        .parse()
        .expect("/bin/ps emitted an RSS integer");
    kib * 1024
}

#[test]
#[ignore = "S070F retained D011 sample; run only in the curator-approved window"]
fn s070f_press_route_measurement_sample() {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let iterations = if cfg!(debug_assertions) { 4096 } else { 32768 };
    let routes = s070f_routes();
    let cold_rss = s070f_rss_bytes();
    for axis in [
        "ascii",
        "ctrl_alt",
        "cursor",
        "function",
        "keypad",
        "composed_utf8",
    ] {
        let route = routes
            .iter()
            .find(|route| route.axis == axis)
            .unwrap_or_else(|| panic!("missing route axis {axis}"));
        let (ns, allocations, requested_bytes) = s070f_measure_route(route, iterations, 80 * 24);
        println!(
            "s070f\tprofile={profile}\taxis={axis}\tns_per_op={ns:.9}\tallocations={allocations}\trequested_bytes={requested_bytes}"
        );
    }
    let ascii = routes
        .iter()
        .find(|route| route.axis == "ascii")
        .expect("ASCII scaling route");
    let (small_ns, _, _) = s070f_measure_route(ascii, iterations, 80 * 24);
    let (large_ns, _, _) = s070f_measure_route(ascii, iterations, 400 * 200);
    let steady_rss = s070f_rss_bytes();
    println!("s070f\tprofile={profile}\trss_cold_bytes={cold_rss}\trss_steady_bytes={steady_rss}");
    println!(
        "s070f\tprofile={profile}\tscaling_small_ns={small_ns:.9}\tscaling_large_ns={large_ns:.9}\tratio={:.9}",
        large_ns / small_ns
    );
}
