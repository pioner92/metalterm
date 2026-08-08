//! Keyboard events → the bytes a terminal application expects.
//!
//! This is pure translation with no AppKit types in the signature, so it is testable
//! without a window.

/// Virtual key codes we handle specially. These are `kVK_*` from `Carbon/Events.h`,
/// which is still the canonical table for `NSEvent.keyCode`.
pub mod vk {
    pub const RETURN: u16 = 0x24;
    pub const TAB: u16 = 0x30;
    pub const DELETE: u16 = 0x33; // Backspace
    pub const ESCAPE: u16 = 0x35;
    pub const FORWARD_DELETE: u16 = 0x75;
    pub const HOME: u16 = 0x73;
    pub const END: u16 = 0x77;
    pub const PAGE_UP: u16 = 0x74;
    pub const PAGE_DOWN: u16 = 0x79;
    pub const LEFT: u16 = 0x7B;
    pub const RIGHT: u16 = 0x7C;
    pub const DOWN: u16 = 0x7D;
    pub const UP: u16 = 0x7E;
    pub const F1: u16 = 0x7A;
    pub const F2: u16 = 0x78;
    pub const F3: u16 = 0x63;
    pub const F4: u16 = 0x76;
    pub const F5: u16 = 0x60;
    pub const F6: u16 = 0x61;
    pub const F7: u16 = 0x62;
    pub const F8: u16 = 0x64;
    pub const F9: u16 = 0x65;
    pub const F10: u16 = 0x6D;
    pub const F11: u16 = 0x67;
    pub const F12: u16 = 0x6F;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Modifiers {
    pub control: bool,
    pub option: bool,
    pub shift: bool,
    pub command: bool,
}

/// Whether this physical key expresses deletion of editable text.
///
/// The byte sequence alone is not enough: DEL and CSI 3~ may also arrive from paste,
/// automation, or application output. Decay is armed from the native key event only.
pub fn is_text_deletion(key_code: u16, mods: Modifiers) -> bool {
    !mods.command && matches!(key_code, vk::DELETE | vk::FORWARD_DELETE)
}

/// Translates a key press into bytes for the pty.
///
/// Returns `None` when the key is not ours to send — Command combinations belong to the
/// application, not the shell.
pub fn encode(key_code: u16, chars: &str, mods: Modifiers) -> Option<Vec<u8>> {
    encode_with_cursor_mode(key_code, chars, mods, false)
}

/// Like [`encode`], with the terminal's DECCKM state.
pub fn encode_with_cursor_mode(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    application_cursor: bool,
) -> Option<Vec<u8>> {
    if mods.command {
        return None;
    }

    let named: Option<&[u8]> = match key_code {
        vk::UP => Some(if application_cursor {
            b"\x1bOA"
        } else {
            b"\x1b[A"
        }),
        vk::DOWN => Some(if application_cursor {
            b"\x1bOB"
        } else {
            b"\x1b[B"
        }),
        vk::RIGHT => Some(if application_cursor {
            b"\x1bOC"
        } else {
            b"\x1b[C"
        }),
        vk::LEFT => Some(if application_cursor {
            b"\x1bOD"
        } else {
            b"\x1b[D"
        }),
        vk::HOME => Some(if application_cursor {
            b"\x1bOH"
        } else {
            b"\x1b[H"
        }),
        vk::END => Some(if application_cursor {
            b"\x1bOF"
        } else {
            b"\x1b[F"
        }),
        vk::PAGE_UP => Some(b"\x1b[5~"),
        vk::PAGE_DOWN => Some(b"\x1b[6~"),
        vk::FORWARD_DELETE => Some(b"\x1b[3~"),
        // DEL, not BS: this is what `stty erase` defaults to on macOS, and sending
        // 0x08 instead makes backspace stop working in readline.
        vk::DELETE => Some(b"\x7f"),
        vk::RETURN => Some(b"\r"),
        vk::TAB => Some(if mods.shift { b"\x1b[Z" } else { b"\t" }),
        vk::ESCAPE => Some(b"\x1b"),
        vk::F1 => Some(b"\x1bOP"),
        vk::F2 => Some(b"\x1bOQ"),
        vk::F3 => Some(b"\x1bOR"),
        vk::F4 => Some(b"\x1bOS"),
        vk::F5 => Some(b"\x1b[15~"),
        vk::F6 => Some(b"\x1b[17~"),
        vk::F7 => Some(b"\x1b[18~"),
        vk::F8 => Some(b"\x1b[19~"),
        vk::F9 => Some(b"\x1b[20~"),
        vk::F10 => Some(b"\x1b[21~"),
        vk::F11 => Some(b"\x1b[23~"),
        vk::F12 => Some(b"\x1b[24~"),
        _ => None,
    };
    if let Some(bytes) = named {
        return Some(bytes.to_vec());
    }

    let mut out = Vec::new();
    for ch in chars.chars() {
        if mods.control
            && let Some(c) = control_byte(ch)
        {
            out.push(c);
            continue;
        }
        if mods.option {
            // Meta as ESC-prefix, which is what shells expect for Alt-b / Alt-f.
            out.push(0x1b);
        }
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    }

    (!out.is_empty()).then_some(out)
}

/// The C0 code for a Control combination, if there is one.
fn control_byte(ch: char) -> Option<u8> {
    match ch {
        'a'..='z' => Some(ch as u8 - b'a' + 1),
        'A'..='Z' => Some(ch as u8 - b'A' + 1),
        '@' | ' ' => Some(0),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' | '?' => Some(0x1f),
        _ => None,
    }
}

/// Wraps pasted text in bracketed-paste markers when the application asked for them.
///
/// Without this, pasting multi-line text into a shell runs every line.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    // Normalize line endings: a pty expects CR, and a paste from a browser often
    // carries CRLF or bare LF.
    let normalized: String = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let mut out = Vec::from(&b"\x1b[200~"[..]);
        out.extend_from_slice(normalized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

#[cfg(test)]
mod tests {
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
    fn only_physical_delete_keys_arm_input_decay() {
        assert!(is_text_deletion(vk::DELETE, plain()));
        assert!(is_text_deletion(vk::FORWARD_DELETE, plain()));
        assert!(!is_text_deletion(vk::RETURN, plain()));

        let command_delete = Modifiers {
            command: true,
            ..plain()
        };
        assert!(!is_text_deletion(vk::DELETE, command_delete));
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
    }

    #[test]
    fn function_keys_send_xterm_sequences() {
        let expected: &[(u16, &[u8])] = &[
            (vk::F1, b"\x1bOP"),
            (vk::F4, b"\x1bOS"),
            (vk::F5, b"\x1b[15~"),
            (vk::F8, b"\x1b[19~"),
            (vk::F12, b"\x1b[24~"),
        ];
        for &(key, sequence) in expected {
            assert_eq!(encode(key, "", plain()).as_deref(), Some(sequence));
        }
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

    #[test]
    fn control_punctuation_maps_correctly() {
        assert_eq!(
            encode(0, " ", ctrl()).unwrap(),
            &[0x00],
            "ctrl-space is NUL"
        );
        assert_eq!(encode(0, "[", ctrl()).unwrap(), &[0x1b], "ctrl-[ is ESC");
        assert_eq!(encode(0, "\\", ctrl()).unwrap(), &[0x1c], "ctrl-\\ is quit");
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
        assert_eq!(encode(vk::RETURN, "\r", cmd), None);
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
}
