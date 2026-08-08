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
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Modifiers {
    pub control: bool,
    pub option: bool,
    pub shift: bool,
    pub command: bool,
}

/// Translates a key press into bytes for the pty.
///
/// Returns `None` when the key is not ours to send — Command combinations belong to the
/// application, not the shell.
pub fn encode(key_code: u16, chars: &str, mods: Modifiers) -> Option<Vec<u8>> {
    if mods.command {
        return None;
    }

    // Cursor and editing keys, in the "normal" (non-application) mode. Application
    // cursor mode (DECCKM) is a later refinement; most programs cope with these.
    let named: Option<&[u8]> = match key_code {
        vk::UP => Some(b"\x1b[A"),
        vk::DOWN => Some(b"\x1b[B"),
        vk::RIGHT => Some(b"\x1b[C"),
        vk::LEFT => Some(b"\x1b[D"),
        vk::HOME => Some(b"\x1b[H"),
        vk::END => Some(b"\x1b[F"),
        vk::PAGE_UP => Some(b"\x1b[5~"),
        vk::PAGE_DOWN => Some(b"\x1b[6~"),
        vk::FORWARD_DELETE => Some(b"\x1b[3~"),
        // DEL, not BS: this is what `stty erase` defaults to on macOS, and sending
        // 0x08 instead makes backspace stop working in readline.
        vk::DELETE => Some(b"\x7f"),
        vk::RETURN => Some(b"\r"),
        vk::TAB => Some(if mods.shift { b"\x1b[Z" } else { b"\t" }),
        vk::ESCAPE => Some(b"\x1b"),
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
    fn arrows_send_csi_sequences() {
        assert_eq!(encode(vk::UP, "", plain()).unwrap(), b"\x1b[A");
        assert_eq!(encode(vk::DOWN, "", plain()).unwrap(), b"\x1b[B");
        assert_eq!(encode(vk::RIGHT, "", plain()).unwrap(), b"\x1b[C");
        assert_eq!(encode(vk::LEFT, "", plain()).unwrap(), b"\x1b[D");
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
        assert_eq!(encode(0, " ", ctrl()).unwrap(), &[0x00], "ctrl-space is NUL");
        assert_eq!(encode(0, "[", ctrl()).unwrap(), &[0x1b], "ctrl-[ is ESC");
        assert_eq!(encode(0, "\\", ctrl()).unwrap(), &[0x1c], "ctrl-\\ is quit");
    }

    #[test]
    fn option_prefixes_with_escape() {
        let opt = Modifiers {
            option: true,
            ..Default::default()
        };
        assert_eq!(encode(0, "b", opt).unwrap(), b"\x1bb", "alt-b for word-back");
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
