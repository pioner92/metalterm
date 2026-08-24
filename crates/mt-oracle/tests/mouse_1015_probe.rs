#![cfg(feature = "ghostty")]

use std::cell::RefCell;
use std::rc::Rc;

use libghostty_vt::key::Mods;
use libghostty_vt::mouse::{Action, Button, Encoder, EncoderSize, Event, Position, TrackingMode};
use libghostty_vt::terminal::{Mode, ModeKind, Options, Terminal};
use serde_json::Value;

const FORMAT_PROBE_COL: u16 = 95;
const FORMAT_PROBE_ROW: u16 = 95;
const CHUNK_SEEDS: [u64; 2] = [0x5eed, 0x1bad_c0de];
const SIZE: EncoderSize = EncoderSize {
    screen_width: 20_000,
    screen_height: 20_000,
    cell_width: 10,
    cell_height: 10,
    padding_top: 0,
    padding_bottom: 0,
    padding_right: 0,
    padding_left: 0,
};

#[derive(Clone, Copy, Debug)]
enum Layout {
    Whole,
    Byte,
    Chunked(u64),
}

#[derive(Clone, Copy)]
struct EventSpec {
    action: Action,
    button: Option<Button>,
    col: u16,
    row: u16,
    mods: Mods,
    any_button_pressed: bool,
}

fn layouts() -> impl Iterator<Item = Layout> {
    [Layout::Whole, Layout::Byte]
        .into_iter()
        .chain(CHUNK_SEEDS.into_iter().map(Layout::Chunked))
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("corpus/mouse/1015/observations.json"))
        .expect("parse checked-in S083 evidence")
}

fn terminal() -> (Terminal<'static, 'static>, Rc<RefCell<Vec<u8>>>) {
    let replies = Rc::new(RefCell::new(Vec::new()));
    let mut terminal = Terminal::new(Options {
        cols: 500,
        rows: 500,
        max_scrollback: 0,
    })
    .expect("construct pinned Ghostty terminal");
    terminal
        .on_pty_write({
            let replies = Rc::clone(&replies);
            move |_terminal, bytes| replies.borrow_mut().extend_from_slice(bytes)
        })
        .expect("install PTY reply capture");
    (terminal, replies)
}

fn write_layout(terminal: &mut Terminal<'_, '_>, bytes: &[u8], layout: Layout) {
    match layout {
        Layout::Whole => terminal.vt_write(bytes),
        Layout::Byte => {
            for byte in bytes {
                terminal.vt_write(std::slice::from_ref(byte));
            }
        }
        Layout::Chunked(mut state) => {
            let mut offset = 0;
            while offset < bytes.len() {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let width = usize::try_from((state >> 32) % 8 + 1).expect("width is at most 8");
                let end = (offset + width).min(bytes.len());
                terminal.vt_write(&bytes[offset..end]);
                offset = end;
            }
        }
    }
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    let mut pairs = hex.as_bytes().chunks_exact(2);
    let bytes = pairs
        .by_ref()
        .map(|pair| {
            let pair = std::str::from_utf8(pair).expect("fixture hex is ASCII");
            u8::from_str_radix(pair, 16).expect("fixture contains valid hex")
        })
        .collect();
    assert!(pairs.remainder().is_empty(), "fixture hex has odd length");
    bytes
}

fn value_str<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("fixture field {field} must be a string"))
}

fn mouse_event(spec: EventSpec) -> Event<'static> {
    let mut event = Event::new().expect("construct mouse event");
    event
        .set_action(spec.action)
        .set_button(spec.button)
        .set_mods(spec.mods)
        .set_position(Position {
            x: f32::from(spec.col) * 10.0 + 1.0,
            y: f32::from(spec.row) * 10.0 + 1.0,
        });
    event
}

fn encode(terminal: &Terminal<'_, '_>, spec: EventSpec, force_tracking: bool) -> Vec<u8> {
    let mut encoder = Encoder::new().expect("construct public Ghostty mouse encoder");
    encoder.set_options_from_terminal(terminal).set_size(SIZE);
    if force_tracking {
        // This changes tracking only, leaving the terminal-derived format untouched and
        // making a constructor/reset format observable even when reporting is disabled.
        encoder.set_tracking_mode(TrackingMode::Any);
    }
    encoder.set_any_button_pressed(spec.any_button_pressed);

    let mut bytes = Vec::new();
    encoder
        .encode_to_vec(&mouse_event(spec), &mut bytes)
        .expect("encode mouse event through public API");
    bytes
}

fn format_probe(terminal: &Terminal<'_, '_>) -> (&'static str, Vec<u8>) {
    let bytes = encode(
        terminal,
        EventSpec {
            action: Action::Press,
            button: Some(Button::Left),
            col: FORMAT_PROBE_COL,
            row: FORMAT_PROBE_ROW,
            mods: Mods::empty(),
            any_button_pressed: false,
        },
        true,
    );
    let format = match bytes.as_slice() {
        b"\x1b[M \x80\x80" => "x10",
        b"\x1b[M \xc2\x80\xc2\x80" => "utf8",
        b"\x1b[32;96;96M" => "urxvt",
        b"\x1b[<0;96;96M" => "sgr",
        b"\x1b[<0;951;951M" => "sgr-pixels",
        other => panic!("unrecognized public Encoder format probe bytes: {other:?}"),
    };
    (format, bytes)
}

fn mode_state(terminal: &Terminal<'_, '_>, mode: Mode) -> bool {
    terminal
        .mode(mode)
        .unwrap_or_else(|error| panic!("Ghostty did not recognize mode {}: {error}", mode.value()))
}

fn assert_mode_bits(terminal: &Terminal<'_, '_>, expected: &Value, context: &str) {
    for (name, mode) in [
        ("1005", Mode::UTF8_MOUSE),
        ("1006", Mode::SGR_MOUSE),
        ("1015", Mode::URXVT_MOUSE),
        ("1016", Mode::SGR_PIXELS_MOUSE),
    ] {
        assert_eq!(
            mode_state(terminal, mode),
            expected[name]
                .as_bool()
                .unwrap_or_else(|| panic!("fixture mode {name} must be boolean")),
            "{context}: terminal state for mode {name}"
        );
    }
}

#[test]
fn lifecycle_recognition_state_format_and_bytes_are_layout_invariant() {
    let fixture = fixture();
    assert_eq!(fixture["schema"], "S083-mouse-1015-probe-v1");

    for case in fixture["lifecycle"]
        .as_array()
        .expect("lifecycle fixture is an array")
    {
        let name = value_str(case, "name");
        let input = hex_bytes(value_str(case, "input_hex"));
        for layout in layouts() {
            let context = format!("{name} through {layout:?}");
            let (mut terminal, replies) = terminal();

            // Public mode lookup is the state-level recognition witness, before any input.
            assert!(
                terminal.mode(Mode::URXVT_MOUSE).is_ok(),
                "{context}: public Terminal API did not recognize 1015"
            );
            write_layout(&mut terminal, &input, layout);

            assert_eq!(
                mode_state(&terminal, Mode::URXVT_MOUSE),
                case["state"].as_bool().expect("lifecycle state is boolean"),
                "{context}: actual terminal state"
            );
            assert_eq!(
                *replies.borrow(),
                hex_bytes(value_str(case, "decrqm_hex")),
                "{context}: DECRQM must report recognition and state independently"
            );

            let (format, probe_bytes) = format_probe(&terminal);
            assert_eq!(format, value_str(case, "selected_format"), "{context}");
            assert_eq!(
                probe_bytes,
                hex_bytes(value_str(case, "format_probe_hex")),
                "{context}: exact format-discriminator bytes"
            );

            let emitted = encode(
                &terminal,
                EventSpec {
                    action: Action::Press,
                    button: Some(Button::Left),
                    col: 2,
                    row: 4,
                    mods: Mods::empty(),
                    any_button_pressed: false,
                },
                false,
            );
            assert_eq!(
                emitted,
                hex_bytes(value_str(case, "emitted_hex")),
                "{context}: bytes actually emitted under terminal tracking state"
            );
        }
    }
}

#[test]
fn decrqm_and_terminal_api_distinguish_1015_from_an_unknown_mode() {
    let unknown = Mode::new(9999, ModeKind::Dec);
    for layout in layouts() {
        let (mut terminal, replies) = terminal();
        assert!(
            terminal.mode(unknown).is_err(),
            "{layout:?}: negative-control mode unexpectedly has a public state"
        );
        write_layout(&mut terminal, b"\x1b[?9999$p", layout);
        assert_eq!(
            *replies.borrow(),
            b"\x1b[?9999;0$y",
            "{layout:?}: negative-control DECRQM must be unrecognized"
        );
    }
}

#[test]
fn format_precedence_is_last_set_and_reset_has_no_enabled_mode_fallback() {
    let fixture = fixture();
    for case in fixture["precedence"]
        .as_array()
        .expect("precedence fixture is an array")
    {
        let name = value_str(case, "name");
        let input = hex_bytes(value_str(case, "input_hex"));
        let reset = hex_bytes(value_str(case, "reset_hex"));
        for layout in layouts() {
            let context = format!("{name} through {layout:?}");
            let (mut terminal, _) = terminal();
            write_layout(&mut terminal, &input, layout);

            assert_mode_bits(&terminal, &case["after_set"]["mode_bits"], &context);
            let (format, bytes) = format_probe(&terminal);
            assert_eq!(
                format,
                value_str(&case["after_set"], "selected_format"),
                "{context}: last DECSET must select the active encoder format"
            );
            assert_eq!(
                bytes,
                hex_bytes(value_str(&case["after_set"], "format_probe_hex")),
                "{context}: exact bytes after both formats are set"
            );

            write_layout(&mut terminal, &reset, layout);
            assert_mode_bits(&terminal, &case["after_reset"]["mode_bits"], &context);
            let (format, bytes) = format_probe(&terminal);
            assert_eq!(
                format,
                value_str(&case["after_reset"], "selected_format"),
                "{context}: DECRST must not be mistaken for fallback to a still-set bit"
            );
            assert_eq!(
                bytes,
                hex_bytes(value_str(&case["after_reset"], "format_probe_hex")),
                "{context}: exact bytes after resetting the active format"
            );
        }
    }
}

fn action(name: &str) -> Action {
    match name {
        "press" => Action::Press,
        "release" => Action::Release,
        "motion" => Action::Motion,
        other => panic!("unknown fixture mouse action {other}"),
    }
}

fn button(name: Option<&str>) -> Option<Button> {
    name.map(|name| match name {
        "left" => Button::Left,
        "middle" => Button::Middle,
        "right" => Button::Right,
        "wheel-up" => Button::Four,
        "wheel-down" => Button::Five,
        other => panic!("unknown fixture mouse button {other}"),
    })
}

fn modifiers(names: &Value) -> Mods {
    names
        .as_array()
        .expect("mods fixture is an array")
        .iter()
        .fold(Mods::empty(), |mods, name| {
            mods | match name.as_str().expect("modifier name is a string") {
                "shift" => Mods::SHIFT,
                "alt" => Mods::ALT,
                "ctrl" => Mods::CTRL,
                other => panic!("unknown fixture mouse modifier {other}"),
            }
        })
}

#[test]
fn urxvt_wire_bytes_cover_actions_modifiers_motion_and_boundaries() {
    let fixture = fixture();
    for layout in layouts() {
        let (mut terminal, _) = terminal();
        write_layout(&mut terminal, b"\x1b[?1003h\x1b[?1015h", layout);
        assert_eq!(format_probe(&terminal).0, "urxvt");

        for case in fixture["wire"]
            .as_array()
            .expect("wire fixture is an array")
        {
            let name = value_str(case, "name");
            let col = u16::try_from(case["col"].as_u64().expect("col is unsigned"))
                .expect("col fits u16");
            let row = u16::try_from(case["row"].as_u64().expect("row is unsigned"))
                .expect("row fits u16");
            let bytes = encode(
                &terminal,
                EventSpec {
                    action: action(value_str(case, "action")),
                    button: button(case["button"].as_str()),
                    col,
                    row,
                    mods: modifiers(&case["mods"]),
                    any_button_pressed: case["any_button_pressed"]
                        .as_bool()
                        .expect("any_button_pressed is boolean"),
                },
                false,
            );
            assert_eq!(
                bytes,
                hex_bytes(value_str(case, "expected_hex")),
                "{name} through {layout:?}: exact public Encoder output"
            );
        }
    }
}
