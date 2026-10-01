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
            | KEYPAD_0
            | KEYPAD_1
            | KEYPAD_2
            | KEYPAD_3
            | KEYPAD_4
            | KEYPAD_5
            | KEYPAD_6
            | KEYPAD_7
            | KEYPAD_8
            | KEYPAD_9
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
            | F1
            | F2
            | F3
            | F4
            | F5
            | F6
            | F7
            | F8
            | F9
            | F10
            | F11
            | F12
            | F13
            | F14
            | F15
            | F16
            | F17
            | F18
            | F19
            | F20
    )
}

pub mod vk {
    // ANSI writing keys. AppKit's numeric key code identifies the physical key and
    // therefore stays stable while the active input source changes. These names follow
    // the W3C/Ghostty physical-key model; their values are the macOS virtual key codes.
    pub const A: u16 = 0x00;
    pub const S: u16 = 0x01;
    pub const D: u16 = 0x02;
    pub const F: u16 = 0x03;
    pub const H: u16 = 0x04;
    pub const G: u16 = 0x05;
    pub const Z: u16 = 0x06;
    pub const X: u16 = 0x07;
    pub const C: u16 = 0x08;
    pub const V: u16 = 0x09;
    pub const B: u16 = 0x0B;
    pub const Q: u16 = 0x0C;
    pub const W: u16 = 0x0D;
    pub const E: u16 = 0x0E;
    pub const R: u16 = 0x0F;
    pub const Y: u16 = 0x10;
    pub const T: u16 = 0x11;
    pub const DIGIT_1: u16 = 0x12;
    pub const DIGIT_2: u16 = 0x13;
    pub const DIGIT_3: u16 = 0x14;
    pub const DIGIT_4: u16 = 0x15;
    pub const DIGIT_6: u16 = 0x16;
    pub const DIGIT_5: u16 = 0x17;
    pub const EQUAL: u16 = 0x18;
    pub const DIGIT_9: u16 = 0x19;
    pub const DIGIT_7: u16 = 0x1A;
    pub const MINUS: u16 = 0x1B;
    pub const DIGIT_8: u16 = 0x1C;
    pub const DIGIT_0: u16 = 0x1D;
    pub const BRACKET_RIGHT: u16 = 0x1E;
    pub const O: u16 = 0x1F;
    pub const U: u16 = 0x20;
    pub const BRACKET_LEFT: u16 = 0x21;
    pub const I: u16 = 0x22;
    pub const P: u16 = 0x23;
    pub const RETURN: u16 = 0x24;
    pub const L: u16 = 0x25;
    pub const J: u16 = 0x26;
    pub const QUOTE: u16 = 0x27;
    pub const K: u16 = 0x28;
    pub const SEMICOLON: u16 = 0x29;
    pub const BACKSLASH: u16 = 0x2A;
    pub const COMMA: u16 = 0x2B;
    pub const SLASH: u16 = 0x2C;
    pub const N: u16 = 0x2D;
    pub const M: u16 = 0x2E;
    pub const PERIOD: u16 = 0x2F;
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
    // that makes them the compatibility carve-out in automatic US mode — see
    // `view::legacy_us_dead_key`.
    pub const GRAVE: u16 = 0x32;
}

/// The ASCII identity used by a shortcut or legacy Control combination.
///
/// Any single ASCII character is authoritative so Latin layouts such as Dvorak and
/// Colemak keep their logical shortcuts, including punctuation. Non-ASCII and missing
/// text falls back to the physical ANSI identity, keeping `Cmd-K` and `Ctrl-C` reachable
/// after switching to Russian, Ukrainian, Arabic, and similar input sources.
///
/// This helper must never be used for ordinary text: its physical fallback deliberately
/// changes the character the active layout produced.
pub fn shortcut_ascii(key_code: u16, chars: &str) -> Option<char> {
    let mut characters = chars.chars();
    if let (Some(character), None) = (characters.next(), characters.next())
        && character.is_ascii()
    {
        return Some(character.to_ascii_lowercase());
    }

    physical_ansi_ascii(key_code)
}

/// Shortcut identity when the caller knows whether the active layout has ASCII letters.
///
/// This resolves the ambiguity an `NSEvent` cannot: Dvorak punctuation is logical, while
/// an ASCII punctuation scalar produced by a non-Latin layout is still the physical key.
pub fn shortcut_ascii_for_layout(
    key_code: u16,
    chars: &str,
    layout_uses_ascii_letters: bool,
) -> Option<char> {
    if layout_uses_ascii_letters || physical_ansi_ascii(key_code).is_none() {
        shortcut_ascii(key_code, chars)
    } else {
        physical_ansi_ascii(key_code).or_else(|| shortcut_ascii(key_code, chars))
    }
}

/// `shortcut_ascii_for_layout` with Shift folded back to the unshifted key:
/// `charactersIgnoringModifiers` keeps Shift, so `⌘⇧]` arrives as `}`.
pub fn shortcut_key_for_layout(
    key_code: u16,
    chars: &str,
    layout_uses_ascii_letters: bool,
    shift: bool,
) -> Option<char> {
    let shortcut = shortcut_ascii_for_layout(key_code, chars, layout_uses_ascii_letters)?;
    Some(if shift {
        us_layout_unshift(shortcut)
    } else {
        shortcut
    })
}

fn physical_ansi_ascii(key_code: u16) -> Option<char> {
    Some(match key_code {
        vk::A => 'a',
        vk::B => 'b',
        vk::C => 'c',
        vk::D => 'd',
        vk::E => 'e',
        vk::F => 'f',
        vk::G => 'g',
        vk::H => 'h',
        vk::I => 'i',
        vk::J => 'j',
        vk::K => 'k',
        vk::L => 'l',
        vk::M => 'm',
        vk::N => 'n',
        vk::O => 'o',
        vk::P => 'p',
        vk::Q => 'q',
        vk::R => 'r',
        vk::S => 's',
        vk::T => 't',
        vk::U => 'u',
        vk::V => 'v',
        vk::W => 'w',
        vk::X => 'x',
        vk::Y => 'y',
        vk::Z => 'z',
        vk::DIGIT_0 => '0',
        vk::DIGIT_1 => '1',
        vk::DIGIT_2 => '2',
        vk::DIGIT_3 => '3',
        vk::DIGIT_4 => '4',
        vk::DIGIT_5 => '5',
        vk::DIGIT_6 => '6',
        vk::DIGIT_7 => '7',
        vk::DIGIT_8 => '8',
        vk::DIGIT_9 => '9',
        vk::EQUAL => '=',
        vk::MINUS => '-',
        vk::BRACKET_LEFT => '[',
        vk::BRACKET_RIGHT => ']',
        vk::BACKSLASH => '\\',
        vk::SEMICOLON => ';',
        vk::QUOTE => '\'',
        vk::COMMA => ',',
        vk::PERIOD => '.',
        vk::SLASH => '/',
        vk::GRAVE => '`',
        _ => return None,
    })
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
    /// Include shifted and physical base-layout key identities for shortcut matching.
    pub const REPORT_ALTERNATE_KEYS: u8 = 4;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardContext {
    /// Negotiated terminal keyboard protocol state.
    pub protocol: KeyboardProtocol,
    /// Cached AppKit layout classification used only by legacy Control fallback.
    pub layout_uses_ascii_letters: bool,
    /// Layout-produced key with Shift removed, when supplied by AppKit.
    pub unshifted_character: Option<char>,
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
    encode_with_keyboard_layout(
        key_code,
        chars,
        mods,
        application_cursor,
        application_keypad,
        newline_mode,
        KeyboardContext {
            protocol: keyboard,
            layout_uses_ascii_letters: true,
            unshifted_character: None,
        },
    )
}

/// [`encode_with_keyboard`] with native keyboard layout context supplied by AppKit.
/// The classification disambiguates legacy Control punctuation; the unshifted character
/// keeps Kitty's main key and Shift alternate faithful to the active layout.
pub fn encode_with_keyboard_layout(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    application_cursor: bool,
    application_keypad: bool,
    newline_mode: bool,
    keyboard: KeyboardContext,
) -> Option<Vec<u8>> {
    if let Some(sequence) = command_editing_sequence(key_code, mods) {
        return Some(sequence);
    }
    if mods.command {
        return None;
    }

    if let Some(sequence) = keyboard_protocol_sequence(
        key_code,
        chars,
        mods,
        keyboard.protocol,
        keyboard.unshifted_character,
    ) {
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

    // Ghostty's non-Roman-layout fallback: AppKit reports Cyrillic (or similar) for
    // `Ctrl-C`, but terminal programs universally expect ETX from the physical/logical C
    // key. The layout-aware helper also makes punctuation physical for non-Roman layouts,
    // preventing an ASCII scalar from the wrong key from impersonating `Ctrl-[`/`]`/`/`.
    // Multi-scalar text is left to the existing loop: it is composed text, not one key.
    let mut characters = chars.chars();
    let one_character = characters.next().is_some() && characters.next().is_none();
    if mods.control
        && !mods.shift
        && (chars.is_empty() || one_character)
        && let Some(character) =
            shortcut_ascii_for_layout(key_code, chars, keyboard.layout_uses_ascii_letters)
    {
        let mut out = Vec::with_capacity(1 + usize::from(mods.option));
        if mods.option {
            out.push(0x1b);
        }
        if let Some(control) = control_byte(character) {
            out.push(control);
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(character.encode_utf8(&mut buf).as_bytes());
        }
        return Some(out);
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
    unshifted_character: Option<char>,
) -> Option<Vec<u8>> {
    if keyboard.kitty_flags != 0 {
        kitty_sequence(
            key_code,
            chars,
            mods,
            keyboard.kitty_flags,
            unshifted_character,
        )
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
fn kitty_sequence(
    key_code: u16,
    chars: &str,
    mods: Modifiers,
    flags: u8,
    unshifted_character: Option<char>,
) -> Option<Vec<u8>> {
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

    // A text key. AppKit supplies the actual unshifted layout character for shifted
    // events; callers without a native event retain the historical US-table fallback.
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
    let unshifted = unshifted_character.unwrap_or_else(|| {
        if mods.shift || flags & kitty::REPORT_ALTERNATE_KEYS == 0 || character.is_alphabetic() {
            us_layout_unshift(character)
        } else {
            // Non-US layouts can put +, &, etc. directly on an unshifted key.
            character
        }
    });
    if flags & kitty::REPORT_ALTERNATE_KEYS == 0 || unshifted.is_control() {
        return Some(csi_u(unshifted as u32, modifier, text));
    }
    let shifted = (mods.shift && character != unshifted).then_some(character);
    // Ghostty omits redundant base identities, including a base already reported as
    // the shifted character. The base comes from the physical PC/ANSI key, never from
    // shortcut_ascii(), which deliberately prefers the active Latin layout.
    let base =
        physical_ansi_ascii(key_code).filter(|base| *base != unshifted && *base != character);
    if shifted.is_none() && base.is_none() {
        return Some(csi_u(unshifted as u32, modifier, text));
    }
    use std::fmt::Write;
    let mut sequence = String::with_capacity(48);
    write!(sequence, "\x1b[{}", unshifted as u32).unwrap();
    if let Some(shifted) = shifted {
        write!(sequence, ":{}", shifted as u32).unwrap();
    }
    if let Some(base) = base {
        if shifted.is_none() {
            sequence.push(':');
        }
        write!(sequence, ":{}", base as u32).unwrap();
    }
    write!(sequence, ";{modifier}").unwrap();
    if let Some(text) = text {
        write!(sequence, ";{}", text as u32).unwrap();
    }
    sequence.push('u');
    Some(sequence.into_bytes())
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
    if level < 2 && !mods.shift && matches!(shortcut_ascii(key_code, chars), Some('c' | 'd')) {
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
        vk::RETURN | vk::KEYPAD_ENTER => {
            meta_prefix(if newline_mode { b"\r\n" } else { b"\r" }, mods.option)
        }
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

/// The editor receiving a file paste, sampled only when paths are inserted. In
/// particular, a Nu launched inside zsh must not inherit zsh's quoting rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellQuoting {
    BashZsh,
    Fish,
    Nushell,
    /// No local shell identity (for example ssh or tmux). Only the literal syntax
    /// shared by our supported shells is safe without knowing the remote editor.
    Portable,
}

impl ShellQuoting {
    pub fn for_process(name: Option<&str>) -> Self {
        match name.map(|name| name.trim_start_matches('-')) {
            Some("nu") => Self::Nushell,
            Some("fish") => Self::Fish,
            Some("zsh" | "bash") => Self::BashZsh,
            _ => Self::Portable,
        }
    }

    /// Appends one literal word for insertion at an unquoted argument boundary,
    /// or leaves `out` untouched when no safe spelling is known. No control bytes
    /// reach the editor to submit a command or trigger completion on paste.
    pub fn push_word(self, out: &mut String, path: &str) -> bool {
        if self == Self::Portable
            && (path.contains(['\'', '!'])
                // Fish interprets \\ and \' even inside single quotes. A final
                // backslash escapes our closing quote; a pair loses one slash.
                || path.ends_with('\\')
                || path.contains("\\\\")
                || path.bytes().any(is_control_byte))
        {
            return false;
        }
        if self == Self::BashZsh {
            push_word(out, path, true);
            return true;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.reserve(path.len() + 8);
        match self {
            Self::Nushell => {
                // Plain double quotes, never $'…': in Nu the latter evaluates
                // parenthesized expressions. Bare-word backslashes do not escape.
                use std::fmt::Write as _;
                out.push('"');
                for ch in path.chars() {
                    match ch {
                        '\\' => out.push_str("\\\\"),
                        '"' => out.push_str("\\\""),
                        c if c.is_ascii() && is_control_byte(c as u8) => {
                            let _ = write!(out, "\\u{{{:x}}}", c as u32);
                        }
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Self::Fish => {
                use std::fmt::Write as _;
                for ch in path.chars() {
                    if ch.is_ascii() && is_control_byte(ch as u8) {
                        let _ = write!(out, "\\x{:02x}", ch as u32);
                    } else {
                        if ch.is_ascii() && SHELL_UNSAFE.contains(&(ch as u8)) {
                            out.push('\\');
                        }
                        out.push(ch);
                    }
                }
            }
            Self::Portable => {
                out.push('\'');
                out.push_str(path);
                out.push('\'');
            }
            Self::BashZsh => unreachable!(),
        }
        true
    }
}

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
#[path = "keys/tests.rs"]
pub(crate) mod tests;
