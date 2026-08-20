//! Keyboard events → the bytes a terminal application expects.
//!
//! This is pure translation with no AppKit types in the signature, so it is testable
//! without a window.

/// Virtual key codes we handle specially. These are `kVK_*` from `Carbon/Events.h`,
/// which is still the canonical table for `NSEvent.keyCode`.
/// Whether a key produces an editing action rather than text.
///
/// These never go through an input method: a Japanese input source must not be given
/// the chance to swallow Return or an arrow key, and the direct encoding in this module
/// is already the right answer for them. Everything else is text, and text is what
/// composition is for.
pub fn is_editing_key(key_code: u16) -> bool {
    use vk::*;
    matches!(
        key_code,
        RETURN
            | KEYPAD_ENTER
            | KEYPAD_DECIMAL
            | KEYPAD_MULTIPLY
            | KEYPAD_PLUS
            | KEYPAD_CLEAR
            | KEYPAD_DIVIDE
            | KEYPAD_MINUS
            | KEYPAD_EQUALS
            | KEYPAD_0 | KEYPAD_1 | KEYPAD_2 | KEYPAD_3 | KEYPAD_4
            | KEYPAD_5 | KEYPAD_6 | KEYPAD_7 | KEYPAD_8 | KEYPAD_9
            | TAB
            | DELETE
            | ESCAPE
            | INSERT
            | FORWARD_DELETE
            | HOME
            | END
            | PAGE_UP
            | PAGE_DOWN
            | LEFT
            | RIGHT
            | DOWN
            | UP
            | F1 | F2 | F3 | F4 | F5 | F6 | F7 | F8 | F9 | F10 | F11 | F12 | F13 | F14 | F15 | F16 | F17 | F18 | F19 | F20
    )
}

pub mod vk {
    pub const RETURN: u16 = 0x24;
    pub const KEYPAD_ENTER: u16 = 0x4C;
    pub const KEYPAD_DECIMAL: u16 = 0x41;
    pub const KEYPAD_MULTIPLY: u16 = 0x43;
    pub const KEYPAD_PLUS: u16 = 0x45;
    pub const KEYPAD_CLEAR: u16 = 0x47;
    pub const KEYPAD_DIVIDE: u16 = 0x4B;
    pub const KEYPAD_MINUS: u16 = 0x4E;
    pub const KEYPAD_EQUALS: u16 = 0x51;
    pub const KEYPAD_0: u16 = 0x52;
    pub const KEYPAD_1: u16 = 0x53;
    pub const KEYPAD_2: u16 = 0x54;
    pub const KEYPAD_3: u16 = 0x55;
    pub const KEYPAD_4: u16 = 0x56;
    pub const KEYPAD_5: u16 = 0x57;
    pub const KEYPAD_6: u16 = 0x58;
    pub const KEYPAD_7: u16 = 0x59;
    pub const KEYPAD_8: u16 = 0x5B;
    pub const KEYPAD_9: u16 = 0x5C;
    pub const TAB: u16 = 0x30;
    pub const DELETE: u16 = 0x33; // Backspace
    pub const ESCAPE: u16 = 0x35;
    pub const INSERT: u16 = 0x72; // Help / Insert on extended keyboards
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
    pub const F13: u16 = 0x69;
    pub const F14: u16 = 0x6B;
    pub const F15: u16 = 0x71;
    pub const F16: u16 = 0x6A;
    pub const F17: u16 = 0x40;
    pub const F18: u16 = 0x4F;
    pub const F19: u16 = 0x50;
    pub const F20: u16 = 0x5A;

    // The stock US layout's dead keys: with Option held these compose an accent onto the
    // next letter (´ ˆ ¨ ˜ `) rather than standing for themselves. Named here because
    // that makes them the one carve-out in this terminal's Option-as-Meta rule — see
    // `view::option_should_reach_ime`.
    pub const E: u16 = 0x0E;
    pub const I: u16 = 0x22;
    pub const U: u16 = 0x20;
    pub const N: u16 = 0x2D;
    pub const GRAVE: u16 = 0x32;
}

/// The kitty keyboard protocol's flag bits, on the encoding side of the seam.
///
/// The same five values `mt_core::term::kitty` parses, written out again rather than
/// imported: these are wire constants from the protocol, and the two crates agree because
/// each is pinned to the protocol's numbers by its own test, not because one borrows the
/// other's type. `mt-shell` is outside the oracle workspace, so nothing differential can
/// witness this file — see `INBOX-R7-02a.md` on what guards it instead.
pub mod kitty {
    /// `Esc` and every `ctrl`/`alt` combination come back as `CSI … u`.
    pub const DISAMBIGUATE: u8 = 1;
    /// Every key becomes an escape sequence, text keys included.
    pub const REPORT_ALL_AS_ESCAPE: u8 = 8;
    /// The text the key would have produced rides along after the modifiers.
    pub const REPORT_ASSOCIATED_TEXT: u8 = 16;
}

/// What the terminal's keyboard modes ask this encoder to do.
///
/// Zero in both fields is the state every program that never spoke either protocol sees,
/// and it is what [`encode_with_modes`] passes — which is why the legacy path below is
/// unreachable-by-construction from a program that did not ask for something else.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyboardProtocol {
    /// The kitty flag stack's top level, as `mt_core::term::KeyboardProtocol::kitty_flags`
    /// reports it.
    pub kitty_flags: u8,
    /// xterm's `modifyOtherKeys` level: 0 off, 1 all but the well-known keys, 2 every
    /// modified key.
    pub modify_other_keys: u8,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
pub fn is_text_deletion(key_code: u16, _mods: Modifiers) -> bool {
    matches!(key_code, vk::DELETE | vk::FORWARD_DELETE)
}

/// Command-key editing bindings that belong to the shell rather than an app menu.
///
/// AppKit routes Command events through `performKeyEquivalent:` before `keyDown:`, so
/// the view uses this predicate to retain the four macOS text-editing gestures.
pub fn is_command_editing_shortcut(key_code: u16, mods: Modifiers) -> bool {
    mods.command
        && !mods.control
        && match key_code {
            // Option makes the arrows `⌘⌥←`/`⌘⌥→`, which move the keyboard between panes.
            // Without this they were claimed here and sent Ctrl-A/Ctrl-E to the shell.
            vk::LEFT | vk::RIGHT => !mods.option,
            vk::DELETE | vk::FORWARD_DELETE => true,
            _ => false,
        }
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
    encode_with_modes(key_code, chars, mods, application_cursor, false, false)
}

/// Complete VT keyboard-mode translation. The three bits are independent: programs
/// routinely enable DECCKM, DECKPAM and LNM in different combinations.
pub fn encode_with_modes(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    application_cursor: bool,
    application_keypad: bool,
    newline_mode: bool,
) -> Option<Vec<u8>> {
    encode_with_keyboard(
        key_code,
        chars,
        mods,
        application_cursor,
        application_keypad,
        newline_mode,
        KeyboardProtocol::default(),
    )
}

/// As [`encode_with_modes`], with the keyboard protocol a program has turned on.
///
/// The two protocols are one decision and not two, which is why they share an entry
/// point: kitty's flag stack and xterm's `modifyOtherKeys` answer the same question — how
/// does a key that has no unambiguous legacy encoding reach the program — and a terminal
/// that has both must not run them at once. Kitty wins where both are on, which is what
/// the flag stack being the newer and more specific request means.
///
/// **`keyboard` at its default leaves this function byte-identical to the legacy path**,
/// because it *is* the legacy path: `keyboard_protocol_sequence` returns `None` and
/// nothing below it was touched.
pub fn encode_with_keyboard(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    application_cursor: bool,
    application_keypad: bool,
    newline_mode: bool,
    keyboard: KeyboardProtocol,
) -> Option<Vec<u8>> {
    if let Some(sequence) = command_editing_sequence(key_code, mods) {
        return Some(sequence);
    }
    if mods.command {
        return None;
    }

    if let Some(sequence) = keyboard_protocol_sequence(key_code, chars, mods, keyboard) {
        return Some(sequence);
    }

    if let Some(sequence) = named_key_sequence(
        key_code,
        mods,
        application_cursor,
        application_keypad,
        newline_mode,
    ) {
        return Some(sequence);
    }

    let mut out = Vec::new();
    for ch in chars.chars() {
        if mods.control
            && let Some(c) = control_byte(ch)
        {
            if mods.option {
                out.push(0x1b);
            }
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

/// The bytes one of the two keyboard protocols asks for, or `None` to encode this key the
/// way every program that never asked has always seen it.
fn keyboard_protocol_sequence(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    keyboard: KeyboardProtocol,
) -> Option<Vec<u8>> {
    if keyboard.kitty_flags != 0 {
        kitty_sequence(key_code, chars, mods, keyboard.kitty_flags)
    } else if keyboard.modify_other_keys != 0 {
        modify_other_keys_sequence(key_code, chars, mods, keyboard.modify_other_keys)
    } else {
        None
    }
}

/// The CSI-u codepoint of the four keys whose legacy encoding is a bare control byte, and
/// which are therefore the ones the protocol exists to disambiguate.
fn kitty_control_key(key_code: u16) -> Option<u32> {
    Some(match key_code {
        vk::ESCAPE => 27,
        vk::RETURN | vk::KEYPAD_ENTER => 13,
        vk::TAB => 9,
        vk::DELETE => 127,
        _ => return None,
    })
}

/// One key under the kitty keyboard protocol.
///
/// `None` means "the legacy bytes are already right", and that is the common answer: the
/// protocol's own rule is that a key which already has an unambiguous encoding keeps it
/// unless `REPORT_ALL_AS_ESCAPE` says otherwise. So a program that turns on
/// `DISAMBIGUATE` alone still sees `\r`, `\t`, `\x1b[A` and plain text exactly as it does
/// today, and only the ambiguous cases move.
fn kitty_sequence(key_code: u16, chars: &str, mods: Modifiers, flags: u8) -> Option<Vec<u8>> {
    let report_all = flags & kitty::REPORT_ALL_AS_ESCAPE != 0;
    let disambiguate = flags & kitty::DISAMBIGUATE != 0;
    let modified = xterm_modifier(mods);
    let modifier = modified.unwrap_or(1);

    if let Some(codepoint) = kitty_control_key(key_code) {
        // Escape is the one key that moves even unmodified: telling `ESC` apart from the
        // first byte of a sequence is the entire point of `DISAMBIGUATE`, and wezterm
        // says so in the same words at `wezterm-input-types/src/lib.rs:1727-1731`.
        let always = report_all || (disambiguate && key_code == vk::ESCAPE);
        if always || modified.is_some() {
            return Some(csi_u(codepoint, modifier, None));
        }
        return None;
    }

    if is_editing_key(key_code) {
        // Named keys already encode unambiguously and keep their bytes — including the
        // modified forms `csi_key` builds. The exception is this terminal's own Option
        // word-motion overrides: `⌥←` sends `ESC b` for the shell's benefit, and a
        // program that asked for the true key event is entitled to the true key event.
        if option_only(mods) {
            return match key_code {
                vk::LEFT => Some(b"\x1b[1;3D".to_vec()),
                vk::RIGHT => Some(b"\x1b[1;3C".to_vec()),
                vk::FORWARD_DELETE => Some(b"\x1b[3;3~".to_vec()),
                _ => None,
            };
        }
        return None;
    }

    // A text key. `chars` is `charactersIgnoringModifiers`, so it is the shifted glyph;
    // the protocol wants the *unshifted* key as the code, which is what the alternate-key
    // flag would report the shifted one beside — and that flag is one of the two this
    // terminal declines (`mt_core::term::kitty::SUPPORTED`).
    let mut characters = chars.chars();
    let character = characters.next()?;
    if characters.next().is_some() {
        // A composed sequence from an input method is not a key event and has no
        // codepoint to report; it goes through as the text it is.
        return None;
    }
    if !(report_all || (disambiguate && (mods.control || mods.option))) {
        return None;
    }
    let text = (flags & kitty::REPORT_ASSOCIATED_TEXT != 0).then_some(character);
    Some(csi_u(us_layout_unshift(character) as u32, modifier, text))
}

/// `CSI unicode-key ; modifiers [; text] u` — the protocol's one general form.
fn csi_u(codepoint: u32, modifier: u8, text: Option<char>) -> Vec<u8> {
    match text {
        Some(character) => {
            format!("\x1b[{codepoint};{modifier};{}u", character as u32).into_bytes()
        }
        None => format!("\x1b[{codepoint};{modifier}u").into_bytes(),
    }
}

/// One key under xterm's `modifyOtherKeys`, which is the same question kitty's
/// `DISAMBIGUATE` asks and a different answer on the wire: `CSI 27 ; modifiers ;
/// codepoint ~` rather than `CSI codepoint ; modifiers u`. One decision point, two
/// emitters — which is exactly wezterm's shape, where both come out of `csi_u_encode`
/// (`termwiz/src/input.rs:585-618`).
///
/// Level 1 leaves the well-known control keys alone and level 2 does not
/// (`termwiz/src/input.rs:597-605`), which is the whole difference between the two: a
/// program at level 1 still gets `0x03` for `Ctrl-C`, and one at level 2 has said it can
/// take `CSI 27 ; 5 ; 99 ~` for it.
fn modify_other_keys_sequence(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    level: u8,
) -> Option<Vec<u8>> {
    // Named keys keep their own encodings: the resource is `modifyOtherKeys`, and a
    // cursor key is not an other key — xterm gives those `modifyCursorKeys`, which this
    // terminal does not vary.
    if is_editing_key(key_code) || !mods.control {
        return None;
    }
    let mut characters = chars.chars();
    let character = characters.next()?;
    if characters.next().is_some() {
        return None;
    }
    if level < 2 && matches!(character, 'c' | 'd') {
        return None;
    }
    let modifier = xterm_modifier(mods)?;
    Some(format!("\x1b[27;{modifier};{}~", character as u32).into_bytes())
}

/// The unshifted key behind a shifted glyph, on a US layout.
///
/// The protocol reports the key, not the glyph: `ctrl+shift+a` is key `a` with two
/// modifiers, not key `A`. macOS hands this encoder `charactersIgnoringModifiers`, which
/// already drops Control and Option but keeps Shift, so this is the one step left. The
/// table is wezterm's (`wezterm-input-types/src/lib.rs:2199-2229`) and the fallback is
/// the same: a character with no single-char lowercase — every non-Latin layout — is its
/// own key.
fn us_layout_unshift(character: char) -> char {
    match character {
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '=',
        '~' => '`',
        '{' => '[',
        '}' => ']',
        '|' => '\\',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        other => {
            let mut lowered = other.to_lowercase();
            match (lowered.next(), lowered.next()) {
                (Some(single), None) => single,
                _ => other,
            }
        }
    }
}

fn command_editing_sequence(key_code: u16, mods: Modifiers) -> Option<Vec<u8>> {
    if !is_command_editing_shortcut(key_code, mods) {
        return None;
    }
    let byte = match key_code {
        vk::LEFT => 0x01,           // Ctrl-A: beginning of line
        vk::RIGHT => 0x05,          // Ctrl-E: end of line
        vk::DELETE => 0x15,         // Ctrl-U: discard line / to beginning
        vk::FORWARD_DELETE => 0x0b, // Ctrl-K: delete to end of line
        _ => return None,
    };
    Some(vec![byte])
}

fn named_key_sequence(
    key_code: u16,
    mods: Modifiers,
    application_cursor: bool,
    application_keypad: bool,
    newline_mode: bool,
) -> Option<Vec<u8>> {
    if application_keypad
        && xterm_modifier(mods).is_none()
        && let Some(final_byte) = application_keypad_final(key_code)
    {
        return Some(vec![0x1b, b'O', final_byte]);
    }
    let sequence = match key_code {
        vk::UP => cursor_key(b'A', mods, application_cursor),
        vk::DOWN => cursor_key(b'B', mods, application_cursor),
        vk::RIGHT if option_only(mods) => b"\x1bf".to_vec(),
        vk::RIGHT => cursor_key(b'C', mods, application_cursor),
        vk::LEFT if option_only(mods) => b"\x1bb".to_vec(),
        vk::LEFT => cursor_key(b'D', mods, application_cursor),
        vk::HOME => cursor_key(b'H', mods, application_cursor),
        vk::END => cursor_key(b'F', mods, application_cursor),
        vk::PAGE_UP => tilde_key(5, mods),
        vk::PAGE_DOWN => tilde_key(6, mods),
        vk::INSERT => tilde_key(2, mods),
        vk::FORWARD_DELETE if option_only(mods) => b"\x1bd".to_vec(),
        vk::FORWARD_DELETE => tilde_key(3, mods),
        vk::DELETE => backspace_key(mods),
        vk::RETURN | vk::KEYPAD_ENTER => meta_prefix(
            if newline_mode { b"\r\n" } else { b"\r" },
            mods.option,
        ),
        vk::TAB if mods.shift && (mods.option || mods.control) => {
            csi_key(1, b'Z', mods).expect("modified tab has a modifier")
        }
        vk::TAB if mods.shift => b"\x1b[Z".to_vec(),
        vk::TAB => meta_prefix(b"\t", mods.option),
        vk::ESCAPE => meta_prefix(b"\x1b", mods.option),
        vk::F1 => function_key(b'P', mods),
        vk::F2 => function_key(b'Q', mods),
        vk::F3 => function_key(b'R', mods),
        vk::F4 => function_key(b'S', mods),
        vk::F5 => tilde_key(15, mods),
        vk::F6 => tilde_key(17, mods),
        vk::F7 => tilde_key(18, mods),
        vk::F8 => tilde_key(19, mods),
        vk::F9 => tilde_key(20, mods),
        vk::F10 => tilde_key(21, mods),
        vk::F11 => tilde_key(23, mods),
        vk::F12 => tilde_key(24, mods),
        vk::F13 => tilde_key(25, mods),
        vk::F14 => tilde_key(26, mods),
        vk::F15 => tilde_key(28, mods),
        vk::F16 => tilde_key(29, mods),
        vk::F17 => tilde_key(31, mods),
        vk::F18 => tilde_key(32, mods),
        vk::F19 => tilde_key(33, mods),
        vk::F20 => tilde_key(34, mods),
        _ => return None,
    };
    Some(sequence)
}

fn application_keypad_final(key_code: u16) -> Option<u8> {
    Some(match key_code {
        vk::KEYPAD_0 => b'p',
        vk::KEYPAD_1 => b'q',
        vk::KEYPAD_2 => b'r',
        vk::KEYPAD_3 => b's',
        vk::KEYPAD_4 => b't',
        vk::KEYPAD_5 => b'u',
        vk::KEYPAD_6 => b'v',
        vk::KEYPAD_7 => b'w',
        vk::KEYPAD_8 => b'x',
        vk::KEYPAD_9 => b'y',
        vk::KEYPAD_DECIMAL => b'n',
        vk::KEYPAD_MULTIPLY => b'j',
        vk::KEYPAD_PLUS => b'k',
        vk::KEYPAD_CLEAR => b'l',
        vk::KEYPAD_DIVIDE => b'o',
        vk::KEYPAD_MINUS => b'm',
        vk::KEYPAD_EQUALS => b'X',
        vk::KEYPAD_ENTER => b'M',
        _ => return None,
    })
}

fn option_only(mods: Modifiers) -> bool {
    mods.option && !mods.shift && !mods.control
}

fn backspace_key(mods: Modifiers) -> Vec<u8> {
    if mods.option {
        // ZLE/readline accept both Meta-DEL and Meta-Control-H for word deletion.
        meta_prefix(if mods.control { b"\x08" } else { b"\x7f" }, true)
    } else if mods.control {
        // Apple Terminal documents Control-H as backward delete.
        vec![0x08]
    } else {
        // DEL, not BS: this is what `stty erase` defaults to on macOS.
        vec![0x7f]
    }
}

fn cursor_key(final_byte: u8, mods: Modifiers, application_cursor: bool) -> Vec<u8> {
    if let Some(sequence) = csi_key(1, final_byte, mods) {
        sequence
    } else if application_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn function_key(final_byte: u8, mods: Modifiers) -> Vec<u8> {
    csi_key(1, final_byte, mods).unwrap_or_else(|| vec![0x1b, b'O', final_byte])
}

fn tilde_key(parameter: u8, mods: Modifiers) -> Vec<u8> {
    csi_key(parameter, b'~', mods).unwrap_or_else(|| {
        let mut sequence = format!("\x1b[{parameter}").into_bytes();
        sequence.push(b'~');
        sequence
    })
}

fn csi_key(parameter: u8, final_byte: u8, mods: Modifiers) -> Option<Vec<u8>> {
    let modifier = xterm_modifier(mods)?;
    let mut sequence = format!("\x1b[{parameter};{modifier}").into_bytes();
    sequence.push(final_byte);
    Some(sequence)
}

/// Xterm's modifier parameter: 1 + Shift + 2*Alt + 4*Control.
fn xterm_modifier(mods: Modifiers) -> Option<u8> {
    let bits = u8::from(mods.shift) + 2 * u8::from(mods.option) + 4 * u8::from(mods.control);
    (bits != 0).then_some(bits + 1)
}

fn meta_prefix(bytes: &[u8], meta: bool) -> Vec<u8> {
    let mut sequence = Vec::with_capacity(bytes.len() + usize::from(meta));
    if meta {
        sequence.push(0x1b);
    }
    sequence.extend_from_slice(bytes);
    sequence
}

/// The C0 code for a Control combination, if there is one.
fn control_byte(ch: char) -> Option<u8> {
    match ch {
        'a'..='z' => Some(ch as u8 - b'a' + 1),
        'A'..='Z' => Some(ch as u8 - b'A' + 1),
        '@' | ' ' | '2' => Some(0x00),
        '[' | '{' | '3' => Some(0x1b),
        '\\' | '|' | '4' => Some(0x1c),
        ']' | '}' | '5' => Some(0x1d),
        '^' | '~' | '6' => Some(0x1e),
        '_' | '/' | '7' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

/// Wraps pasted text in bracketed-paste markers when the application asked for them.
///
/// Without this, pasting multi-line text into a shell runs every line.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        // The payload goes in as written: a program that turned `?2004` on has asked to
        // receive it raw, and both input lineages deliver it literally (`R4d-05`). The CR
        // normalisation below is about the other branch and does not reach this one.
        //
        // A payload containing the literal end marker could otherwise terminate the
        // bracketed-paste block early and have its tail land as live keystrokes in the
        // receiving program — classic paste injection. Drop every embedded occurrence;
        // it is not something a legitimate paste needs to contain.
        let sanitized = text.replace("\x1b[201~", "");
        let mut out = Vec::from(&b"\x1b[200~"[..]);
        out.extend_from_slice(sanitized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        // Normalize line endings: a pty expects CR, and a paste from a browser often
        // carries CRLF or bare LF. Here the bytes arrive as if typed, which is what makes
        // the argument hold.
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Characters a shell would otherwise act on, each escaped with a backslash. Ghostty's
/// set, less the whitespace controls — those cannot reach this branch, see below.
const SHELL_UNSAFE: &[u8] = b"\\ ()[]{}<>\"'`!#$&;|*?";

/// Appends `text` to `out` as one word, separated from anything already there by a single
/// space, escaped for a shell when `escape` asks for it.
///
/// The separator lives here and only here. A panel's text field wants the same words
/// joined the same way but *not* escaped — its query has no shell in it — and open-coding
/// that at the second call site is how the two rules drift apart.
///
/// Writing into the caller's buffer rather than returning a `String` is what lets a drop of
/// several files cost one allocation instead of one per path.
pub fn push_word(out: &mut String, text: &str, escape: bool) {
    if !out.is_empty() {
        out.push(' ');
    }
    if !escape {
        out.push_str(text);
        return;
    }
    let path = text;
    out.reserve(path.len() + 8);
    // The bytes go in as if typed, so a control byte is a keystroke rather than a
    // character: a newline at a prompt is Enter, and a tab is completion. Backslashes
    // cannot rescue either — `\` before a newline is a line continuation, which *removes*
    // the newline instead of escaping it, and would leave the tail of the name running as
    // a command. ANSI-C quoting spells them instead, so none is ever put on the wire.
    if path.bytes().any(is_control_byte) {
        push_ansi_c_quoted(out, path);
        return;
    }
    for ch in path.chars() {
        // Only ASCII can be shell-significant; every byte of a multi-byte character is
        // >= 0x80, so this never splits one.
        if ch.is_ascii() && SHELL_UNSAFE.contains(&(ch as u8)) {
            out.push('\\');
        }
        out.push(ch);
    }
}

fn is_control_byte(b: u8) -> bool {
    b < 0x20 || b == 0x7f
}

/// `$'…'`, understood by bash and zsh. fish has no such form and shows it literally, which
/// is wrong but still inert — the point of this branch is that nothing executes either way.
fn push_ansi_c_quoted(out: &mut String, path: &str) {
    use std::fmt::Write as _;

    out.push_str("$'");
    for ch in path.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii() && is_control_byte(c as u8) => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('\'');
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
            encode_with_cursor_mode(vk::UP, "", modified(true, false, false, false), true,)
                .unwrap(),
            b"\x1b[1;2A",
            "modified cursor keys use CSI even in DECCKM mode"
        );
    }

    #[test]
    fn application_keypad_mode_uses_physical_keypad_ss3_sequences() {
        let modes = |key, chars| {
            encode_with_modes(key, chars, plain(), false, true, false).unwrap()
        };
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
        assert_eq!(encode_paste("one\ntwo", true), b"\x1b[200~one\ntwo\x1b[201~");
        assert_eq!(encode_paste("one\r\ntwo", true), b"\x1b[200~one\r\ntwo\x1b[201~");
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
        assert_eq!(occurrences, 1, "exactly one end marker: the real one this fn appends");
        assert!(out.ends_with(end));
    }

    #[test]
    fn f16_through_f20_are_recognized_as_editing_keys() {
        // Use this platform's actual NSEvent key codes for F16-F20; check the existing
        // is_editing_key match arms and named_key_sequence's F13-F15 handling for the
        // numbering convention already in use in this file, and extend it.
        for code in f16_to_f20_keycodes() {
            assert!(is_editing_key(*code), "keycode {code} (F16-F20) must route to keys::encode, not IME");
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
            (vk::TAB, "\t", modified(true, false, false, false), b"\x1b[Z"),
            (vk::DELETE, "\u{8}", plain(), b"\x7f"),
            (vk::DELETE, "\u{8}", modified(false, true, false, false), b"\x1b\x7f"),
            (vk::UP, "", plain(), b"\x1b[A"),
            (vk::UP, "", modified(false, false, true, false), b"\x1b[1;5A"),
            (vk::LEFT, "", modified(false, true, false, false), b"\x1bb"),
            (vk::RIGHT, "", modified(false, true, false, false), b"\x1bf"),
            (vk::FORWARD_DELETE, "", modified(false, true, false, false), b"\x1bd"),
            (vk::F1, "", plain(), b"\x1bOP"),
            (vk::F5, "", modified(true, false, false, false), b"\x1b[15;2~"),
            (vk::PAGE_UP, "", plain(), b"\x1b[5~"),
        ];
        for &(key_code, chars, mods, expected) in cases {
            assert_eq!(
                encode_with_keyboard(key_code, chars, mods, false, false, false, none)
                    .as_deref(),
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

    /// `DISAMBIGUATE` alone, which is the flag every one of the named consumers actually
    /// sets. Only the ambiguous keys move; everything else is the fallback above.
    #[test]
    fn kitty_disambiguation_moves_only_the_keys_that_were_ambiguous() {
        let d = kitty::DISAMBIGUATE;
        // Escape is the reason the flag exists, and it moves even unmodified.
        assert_eq!(kitty_encode(vk::ESCAPE, "\x1b", plain(), d), b"\x1b[27;1u");
        assert_eq!(kitty_encode(vk::ESCAPE, "\x1b", ctrl(), d), b"\x1b[27;5u");
        // A control combination is a key with a modifier, not a C0 byte.
        assert_eq!(kitty_encode(0, "a", ctrl(), d), b"\x1b[97;5u");
        assert_eq!(
            kitty_encode(0, "b", modified(false, true, false, false), d),
            b"\x1b[98;3u"
        );
        // Everything with an unambiguous legacy encoding keeps it.
        assert_eq!(kitty_encode(0, "a", plain(), d), b"a");
        assert_eq!(kitty_encode(0, "A", modified(true, false, false, false), d), b"A");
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
        assert_eq!(kitty_encode(vk::FORWARD_DELETE, "", option, d), b"\x1b[3;3~");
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
        assert_eq!(kitty_encode(vk::ESCAPE, "\x1b", plain(), all), b"\x1b[27;1u");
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
        let flags = kitty::DISAMBIGUATE
            | kitty::REPORT_ALL_AS_ESCAPE
            | kitty::REPORT_ASSOCIATED_TEXT;
        assert_eq!(kitty_encode(0, "a", plain(), flags), b"\x1b[97;1;97u");
        assert_eq!(
            kitty_encode(0, "A", modified(true, false, false, false), flags),
            b"\x1b[97;2;65u",
            "the key is unshifted, the text it produced is not"
        );
        // A key that produces no text reports none rather than an empty field.
        assert_eq!(kitty_encode(vk::RETURN, "\r", plain(), flags), b"\x1b[13;1u");
    }

    /// An input method's composed output is not a key event and has no codepoint to
    /// report; it goes through as the text it is, under every flag.
    #[test]
    fn kitty_leaves_composed_input_alone() {
        let flags = kitty::DISAMBIGUATE | kitty::REPORT_ALL_AS_ESCAPE;
        assert_eq!(kitty_encode(0, "日本", plain(), flags), "日本".as_bytes());
    }

    fn other_keys(level: u8) -> KeyboardProtocol {
        KeyboardProtocol {
            kitty_flags: 0,
            modify_other_keys: level,
        }
    }

    fn other_keys_encode(key_code: u16, chars: &str, mods: Modifiers, level: u8) -> Vec<u8> {
        encode_with_keyboard(key_code, chars, mods, false, false, false, other_keys(level))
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
        assert_eq!(other_keys_encode(0, "a", ctrl(), 1), b"\x1b[27;5;97~");
        assert_eq!(other_keys_encode(0, "c", ctrl(), 2), b"\x1b[27;5;99~");
        assert_eq!(other_keys_encode(0, "d", ctrl(), 2), b"\x1b[27;5;100~");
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
                encode_with_keyboard(vk::LEFT, "", cmd, false, false, false, keyboard)
                    .as_deref(),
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
}
