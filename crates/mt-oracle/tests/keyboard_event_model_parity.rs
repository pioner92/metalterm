#![cfg(feature = "ghostty")]

use std::fmt::Write as _;

use libghostty_vt::key::{Action, Encoder, Event, Key, Mods};
use libghostty_vt::terminal::{Options, Terminal};

const CHUNK_SEEDS: [u64; 2] = [0x5eed, 0x1bad_c0de];
const LAST_PINNED_KEY: u32 = 175;
const CORPUS: &str = include_str!("corpus/keyboard-event-model/pinned-ghostty-0.2.1.tsv");

#[derive(Clone, Copy, Debug)]
enum Layout {
    Whole,
    Byte,
    Chunked(u64),
}

#[derive(Clone, Copy)]
enum Utf8<'a> {
    Absent,
    Present(&'a str),
}

#[derive(Clone, Copy)]
struct CrossCase<'a> {
    name: &'a str,
    terminal_input: &'a [u8],
    action: Action,
    key: Key,
    mods: Mods,
    consumed_mods: Mods,
    composing: bool,
    utf8: Utf8<'a>,
    unshifted: char,
}

fn cross_cases() -> Vec<CrossCase<'static>> {
    use Action::{Press, Release, Repeat};
    use Key::*;

    let plain = Mods::empty();
    let kitty_disambiguate = b"\x1b[>1u";
    let kitty_events = b"\x1b[>3u";
    let kitty_alternates = b"\x1b[>5u";
    let kitty_all = b"\x1b[>9u";
    let kitty_associated = b"\x1b[>25u";
    vec![
        CrossCase {
            name: "ascii-plain",
            terminal_input: b"",
            action: Press,
            key: A,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "ascii-ctrl",
            terminal_input: b"",
            action: Press,
            key: C,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("c"),
            unshifted: 'c',
        },
        CrossCase {
            name: "ascii-alt",
            terminal_input: b"",
            action: Press,
            key: B,
            mods: Mods::ALT,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("b"),
            unshifted: 'b',
        },
        CrossCase {
            name: "ascii-alt-ctrl",
            terminal_input: b"",
            action: Press,
            key: A,
            mods: Mods::ALT | Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "ascii-shift-consumed",
            terminal_input: b"",
            action: Press,
            key: A,
            mods: Mods::SHIFT,
            consumed_mods: Mods::SHIFT,
            composing: false,
            utf8: Utf8::Present("A"),
            unshifted: 'a',
        },
        CrossCase {
            name: "unicode-latin",
            terminal_input: b"",
            action: Press,
            key: E,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("é"),
            unshifted: 'e',
        },
        CrossCase {
            name: "unicode-cjk",
            terminal_input: b"",
            action: Press,
            key: Unidentified,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("日本"),
            unshifted: '\0',
        },
        CrossCase {
            name: "unicode-composed",
            terminal_input: b"",
            action: Press,
            key: E,
            mods: plain,
            consumed_mods: plain,
            composing: true,
            utf8: Utf8::Present("e\u{301}"),
            unshifted: 'e',
        },
        CrossCase {
            name: "utf8-absent",
            terminal_input: b"",
            action: Press,
            key: Enter,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "utf8-empty",
            terminal_input: b"",
            action: Press,
            key: A,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present(""),
            unshifted: 'a',
        },
        CrossCase {
            name: "utf8-nul",
            terminal_input: b"",
            action: Press,
            key: A,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("\0"),
            unshifted: 'a',
        },
        CrossCase {
            name: "unshifted-uppercase",
            terminal_input: kitty_alternates,
            action: Press,
            key: A,
            mods: Mods::SHIFT,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("A"),
            unshifted: 'a',
        },
        CrossCase {
            name: "unshifted-non-latin",
            terminal_input: kitty_alternates,
            action: Press,
            key: Unidentified,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("Ф"),
            unshifted: 'ф',
        },
        CrossCase {
            name: "enter",
            terminal_input: b"",
            action: Press,
            key: Enter,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "backspace",
            terminal_input: b"",
            action: Press,
            key: Backspace,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "delete",
            terminal_input: b"",
            action: Press,
            key: Delete,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "arrow-normal",
            terminal_input: b"",
            action: Press,
            key: ArrowUp,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "arrow-application",
            terminal_input: b"\x1b[?1h",
            action: Press,
            key: ArrowUp,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "keypad-numeric",
            terminal_input: b"",
            action: Press,
            key: Numpad0,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("0"),
            unshifted: '0',
        },
        CrossCase {
            name: "keypad-application",
            terminal_input: b"\x1b=",
            action: Press,
            key: Numpad0,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("0"),
            unshifted: '0',
        },
        CrossCase {
            name: "keypad-application-no-text",
            terminal_input: b"\x1b=",
            action: Press,
            key: Numpad0,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '0',
        },
        CrossCase {
            name: "keypad-decnkm-no-text",
            terminal_input: b"\x1b[?66h",
            action: Press,
            key: Numpad0,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '0',
        },
        CrossCase {
            name: "keypad-num-lock",
            terminal_input: b"\x1b=",
            action: Press,
            key: Numpad0,
            mods: Mods::NUM_LOCK,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("0"),
            unshifted: '0',
        },
        CrossCase {
            name: "keypad-ignore-num-lock",
            terminal_input: b"\x1b=\x1b[?1035h",
            action: Press,
            key: Numpad0,
            mods: Mods::NUM_LOCK,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '0',
        },
        CrossCase {
            name: "keypad-enter-application",
            terminal_input: b"\x1b=",
            action: Press,
            key: NumpadEnter,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "function-f1",
            terminal_input: b"",
            action: Press,
            key: F1,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "function-f5-ctrl",
            terminal_input: b"",
            action: Press,
            key: F5,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "function-f25",
            terminal_input: b"",
            action: Press,
            key: F25,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Absent,
            unshifted: '\0',
        },
        CrossCase {
            name: "kitty-press",
            terminal_input: kitty_events,
            action: Press,
            key: A,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "kitty-repeat",
            terminal_input: kitty_events,
            action: Repeat,
            key: A,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "kitty-release",
            terminal_input: kitty_events,
            action: Release,
            key: A,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "kitty-release-disabled",
            terminal_input: kitty_disambiguate,
            action: Release,
            key: A,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "kitty-report-all",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "kitty-associated",
            terminal_input: kitty_associated,
            action: Press,
            key: A,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "kitty-associated-plain",
            terminal_input: kitty_associated,
            action: Press,
            key: A,
            mods: plain,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "mode-alt-prefix",
            terminal_input: b"\x1b[?1036h",
            action: Press,
            key: B,
            mods: Mods::ALT,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("b"),
            unshifted: 'b',
        },
        CrossCase {
            name: "modify-other-keys",
            terminal_input: b"\x1b[>4;2m",
            action: Press,
            key: A,
            mods: Mods::CTRL,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "mods-shift-side",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::SHIFT | Mods::SHIFT_SIDE,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("A"),
            unshifted: 'a',
        },
        CrossCase {
            name: "mods-alt-side",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::ALT | Mods::ALT_SIDE,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "mods-ctrl-side",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::CTRL | Mods::CTRL_SIDE,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "mods-super-side",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::SUPER | Mods::SUPER_SIDE,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "mods-locks",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::CAPS_LOCK | Mods::NUM_LOCK,
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("A"),
            unshifted: 'a',
        },
        CrossCase {
            name: "mods-all",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::all(),
            consumed_mods: plain,
            composing: false,
            utf8: Utf8::Present("A"),
            unshifted: 'a',
        },
        CrossCase {
            name: "consumed-shift",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::SHIFT | Mods::CTRL,
            consumed_mods: Mods::SHIFT,
            composing: false,
            utf8: Utf8::Present("A"),
            unshifted: 'a',
        },
        CrossCase {
            name: "consumed-alt-side",
            terminal_input: kitty_all,
            action: Press,
            key: A,
            mods: Mods::ALT | Mods::ALT_SIDE | Mods::CTRL,
            consumed_mods: Mods::ALT | Mods::ALT_SIDE,
            composing: false,
            utf8: Utf8::Present("a"),
            unshifted: 'a',
        },
        CrossCase {
            name: "composing-kitty",
            terminal_input: kitty_all,
            action: Press,
            key: E,
            mods: Mods::ALT,
            consumed_mods: plain,
            composing: true,
            utf8: Utf8::Present("é"),
            unshifted: 'e',
        },
    ]
}

fn layouts() -> impl Iterator<Item = Layout> {
    [Layout::Whole, Layout::Byte]
        .into_iter()
        .chain(CHUNK_SEEDS.into_iter().map(Layout::Chunked))
}

fn terminal(input: &[u8], layout: Layout) -> Terminal<'static, 'static> {
    let mut terminal = Terminal::new(Options {
        cols: 80,
        rows: 24,
        max_scrollback: 0,
    })
    .expect("construct pinned Ghostty terminal");
    match layout {
        Layout::Whole => terminal.vt_write(input),
        Layout::Byte => {
            for byte in input {
                terminal.vt_write(std::slice::from_ref(byte));
            }
        }
        Layout::Chunked(mut state) => {
            let mut offset = 0;
            while offset < input.len() {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let width = usize::try_from((state >> 32) % 8 + 1).expect("bounded width");
                let end = (offset + width).min(input.len());
                terminal.vt_write(&input[offset..end]);
                offset = end;
            }
        }
    }
    terminal
}

fn event(case: CrossCase<'_>) -> Event<'static> {
    let mut event = Event::new().expect("construct public Ghostty key event");
    event
        .set_action(case.action)
        .set_key(case.key)
        .set_mods(case.mods)
        .set_consumed_mods(case.consumed_mods)
        .set_composing(case.composing)
        .set_unshifted_codepoint(case.unshifted);
    match case.utf8 {
        Utf8::Absent => {
            event.set_utf8::<&str>(None);
        }
        Utf8::Present(text) => {
            event.set_utf8(Some(text));
        }
    }
    event
}

fn encode(terminal: &Terminal<'_, '_>, event: &Event<'_>) -> Vec<u8> {
    let mut encoder = Encoder::new().expect("construct public Ghostty key encoder");
    encoder.set_options_from_terminal(terminal);
    let mut output = [0; 256];
    let written = encoder
        .encode(event, &mut output)
        .expect("encode through public Ghostty key API");
    output[..written].to_vec()
}

fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".into();
    }
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(result, "{byte:02x}").expect("String formatting cannot fail");
    }
    result
}

fn utf8_observation(event: &mut Event<'_>) -> String {
    match event.utf8() {
        None => "none".into(),
        Some(text) => format!("some:{}", hex(text.as_bytes())),
    }
}

fn public_snapshot() -> String {
    let default_terminal = terminal(b"", Layout::Whole);
    let mut snapshot = String::from("# libghostty-vt 0.2.1 public key encoder evidence\n");
    for raw in 0..=LAST_PINNED_KEY {
        let key = Key::try_from(raw).unwrap_or_else(|_| panic!("missing pinned Key {raw}"));
        let mut event = Event::new().expect("construct public Ghostty key event");
        event
            .set_action(Action::Press)
            .set_key(key)
            .set_mods(Mods::empty())
            .set_consumed_mods(Mods::empty())
            .set_composing(false)
            .set_utf8::<&str>(None)
            .set_unshifted_codepoint('\0');
        let output = encode(&default_terminal, &event);
        writeln!(snapshot, "key\t{raw}\t{key:?}\t{}", hex(&output))
            .expect("String formatting cannot fail");
    }
    assert!(
        Key::try_from(LAST_PINNED_KEY + 1).is_err(),
        "update the literal corpus when the pinned public Key enum grows"
    );

    for case in cross_cases() {
        let mut whole_event = event(case);
        assert_eq!(whole_event.action(), case.action, "{} action", case.name);
        assert_eq!(whole_event.key(), case.key, "{} key", case.name);
        assert_eq!(whole_event.mods(), case.mods, "{} mods", case.name);
        assert_eq!(
            whole_event.consumed_mods(),
            case.consumed_mods,
            "{} consumed mods",
            case.name
        );
        assert_eq!(
            whole_event.is_composing(),
            case.composing,
            "{} composing",
            case.name
        );
        assert_eq!(
            whole_event.unshifted_codepoint(),
            case.unshifted,
            "{} unshifted codepoint",
            case.name
        );
        let utf8 = utf8_observation(&mut whole_event);
        let expected = encode(&terminal(case.terminal_input, Layout::Whole), &whole_event);
        for layout in layouts().skip(1) {
            let actual = encode(&terminal(case.terminal_input, layout), &event(case));
            assert_eq!(actual, expected, "{} under {layout:?}", case.name);
        }
        writeln!(
            snapshot,
            "case\t{}\t{:?}\t{:?}\t{:04x}\t{:04x}\t{}\t{}\t{}\t{}\t{}",
            case.name,
            whole_event.action(),
            whole_event.key(),
            whole_event.mods().bits(),
            whole_event.consumed_mods().bits(),
            whole_event.is_composing(),
            utf8,
            whole_event.unshifted_codepoint() as u32,
            hex(case.terminal_input),
            hex(&expected),
        )
        .expect("String formatting cannot fail");
    }
    snapshot
}

#[test]
fn pinned_public_key_event_and_encoder_snapshot_is_immutable() {
    assert_eq!(public_snapshot(), CORPUS);
}
