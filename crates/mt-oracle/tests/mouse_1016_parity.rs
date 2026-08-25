#![cfg(feature = "ghostty")]

use std::cell::RefCell;
use std::rc::Rc;

use libghostty_vt::key::Mods;
use libghostty_vt::mouse::{Action, Button, Encoder, EncoderSize, Event, Position, TrackingMode};
use libghostty_vt::terminal::{Mode, Options, Terminal};
use mt_core::Term;
use mt_core::mouse::{
    Button as MtButton, MouseEvent as MtEvent, MouseModifiers as MtMods, Tracking,
    encode as mt_encode, encode_pixels as mt_encode_pixels,
};

const CORPUS: &str = include_str!("corpus/mouse/sgr-pixels.tsv");
const CHUNK_SEEDS: [u64; 2] = [0x5eed, 0x1bad_c0de];
const NORMAL_SIZE: EncoderSize = EncoderSize {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Format {
    Legacy,
    Sgr,
    SgrPixels,
}

#[derive(Debug)]
struct WireCase<'a> {
    name: &'a str,
    action: &'a str,
    button: &'a str,
    x: f32,
    y: f32,
    mods: &'a str,
    any_button_pressed: bool,
    size: &'a str,
    pixel: Option<(u32, u32)>,
    expected: Vec<u8>,
}

#[derive(Clone, Copy)]
struct LifecycleCase {
    name: &'static str,
    input: &'static [u8],
    bits: (bool, bool),
    replies: &'static [u8],
    format: Format,
}

fn layouts() -> impl Iterator<Item = Layout> {
    [Layout::Whole, Layout::Byte]
        .into_iter()
        .chain(CHUNK_SEEDS.into_iter().map(Layout::Chunked))
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    if hex == "-" {
        return Vec::new();
    }
    let mut pairs = hex.as_bytes().chunks_exact(2);
    let bytes = pairs
        .by_ref()
        .map(|pair| {
            let pair = std::str::from_utf8(pair).expect("corpus hex is ASCII");
            u8::from_str_radix(pair, 16).expect("corpus contains valid hex")
        })
        .collect();
    assert!(pairs.remainder().is_empty(), "corpus hex has odd length");
    bytes
}

fn wire_cases() -> impl Iterator<Item = WireCase<'static>> {
    CORPUS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next().expect("case name");
            let action = fields.next().expect("action");
            let button = fields.next().expect("button");
            let x = fields.next().expect("x").parse().expect("x is f32");
            let y = fields.next().expect("y").parse().expect("y is f32");
            let mods = fields.next().expect("modifiers");
            let any_button_pressed = fields.next().expect("any button") == "1";
            let size = fields.next().expect("size");
            let pixel_x = fields.next().expect("pixel x");
            let pixel_y = fields.next().expect("pixel y");
            let pixel = match (pixel_x, pixel_y) {
                ("-", "-") => None,
                (x, y) => Some((
                    x.parse().expect("pixel x is u32"),
                    y.parse().expect("pixel y is u32"),
                )),
            };
            let expected = hex_bytes(fields.next().expect("expected hex"));
            assert!(fields.next().is_none(), "extra corpus field in {name}");
            WireCase {
                name,
                action,
                button,
                x,
                y,
                mods,
                any_button_pressed,
                size,
                pixel,
                expected,
            }
        })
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

fn write_ghostty(terminal: &mut Terminal<'_, '_>, bytes: &[u8], layout: Layout) {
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

fn write_mt(term: &mut Term, bytes: &[u8], layout: Layout) {
    match layout {
        Layout::Whole => term.advance(bytes, 0),
        Layout::Byte => {
            for byte in bytes {
                term.advance(std::slice::from_ref(byte), 0);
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
                term.advance(&bytes[offset..end], 0);
                offset = end;
            }
        }
    }
}

fn ghostty_action(action: &str) -> Action {
    match action {
        "press" => Action::Press,
        "release" => Action::Release,
        "motion" => Action::Motion,
        other => panic!("unknown action {other}"),
    }
}

fn ghostty_button(button: &str) -> Option<Button> {
    match button {
        "-" => None,
        "left" => Some(Button::Left),
        "middle" => Some(Button::Middle),
        "right" => Some(Button::Right),
        "wheel-up" => Some(Button::Four),
        "wheel-down" => Some(Button::Five),
        other => panic!("unknown button {other}"),
    }
}

fn ghostty_mods(mods: &str) -> Mods {
    mods.split('+').fold(Mods::empty(), |result, modifier| {
        result
            | match modifier {
                "-" => Mods::empty(),
                "shift" => Mods::SHIFT,
                "alt" => Mods::ALT,
                "ctrl" => Mods::CTRL,
                other => panic!("unknown modifier {other}"),
            }
    })
}

fn mt_mods(mods: &str) -> MtMods {
    let mut result = MtMods::default();
    for modifier in mods.split('+') {
        match modifier {
            "-" => {}
            "shift" => result.shift = true,
            "alt" => result.alt = true,
            "ctrl" => result.control = true,
            other => panic!("unknown modifier {other}"),
        }
    }
    result
}

fn mt_button(button: &str) -> MtButton {
    match button {
        "-" | "left" => MtButton::Left,
        "middle" => MtButton::Middle,
        "right" => MtButton::Right,
        "wheel-up" => MtButton::WheelUp,
        "wheel-down" => MtButton::WheelDown,
        other => panic!("unknown button {other}"),
    }
}

fn mt_event(case: &WireCase<'_>) -> MtEvent {
    match (case.action, case.button, case.any_button_pressed) {
        ("press", "wheel-up" | "wheel-down", _) => MtEvent::Wheel,
        ("press", _, _) => MtEvent::Press,
        ("release", _, _) => MtEvent::Release,
        ("motion", "-", _) => MtEvent::Motion,
        ("motion", _, true) => MtEvent::Drag,
        ("motion", _, false) => MtEvent::Motion,
        other => panic!("unsupported mt event mapping {other:?}"),
    }
}

fn encoder_size(name: &str) -> Option<EncoderSize> {
    match name {
        "missing" => None,
        "normal" => Some(NORMAL_SIZE),
        "padded" => Some(EncoderSize {
            padding_left: 7,
            padding_top: 11,
            ..NORMAL_SIZE
        }),
        "large" => Some(EncoderSize {
            screen_width: 600_001,
            screen_height: 600_001,
            ..NORMAL_SIZE
        }),
        "zero-cell" => Some(EncoderSize {
            cell_width: 0,
            cell_height: 0,
            ..NORMAL_SIZE
        }),
        "zero-screen" => Some(EncoderSize {
            screen_width: 0,
            screen_height: 0,
            ..NORMAL_SIZE
        }),
        "zero-all" => Some(EncoderSize {
            screen_width: 0,
            screen_height: 0,
            cell_width: 0,
            cell_height: 0,
            ..NORMAL_SIZE
        }),
        other => panic!("unknown encoder size {other}"),
    }
}

fn ghostty_wire(terminal: &Terminal<'_, '_>, case: &WireCase<'_>) -> Vec<u8> {
    let mut encoder = Encoder::new().expect("construct public Ghostty mouse encoder");
    encoder.set_options_from_terminal(terminal);
    if let Some(size) = encoder_size(case.size) {
        encoder.set_size(size);
    }
    encoder.set_any_button_pressed(case.any_button_pressed);
    let mut event = Event::new().expect("construct public Ghostty mouse event");
    event
        .set_action(ghostty_action(case.action))
        .set_button(ghostty_button(case.button))
        .set_mods(ghostty_mods(case.mods))
        .set_position(Position {
            x: case.x,
            y: case.y,
        });
    let mut bytes = Vec::new();
    encoder
        .encode_to_vec(&event, &mut bytes)
        .expect("encode through public Ghostty mouse API");
    bytes
}

fn mt_wire(tracking: Tracking, case: &WireCase<'_>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(32);
    if let Some((x, y)) = case.pixel {
        mt_encode_pixels(
            tracking,
            mt_event(case),
            mt_button(case.button),
            x,
            y,
            mt_mods(case.mods),
            &mut bytes,
        );
    }
    bytes
}

fn mode_state(terminal: &Terminal<'_, '_>, mode: Mode) -> bool {
    terminal
        .mode(mode)
        .unwrap_or_else(|error| panic!("Ghostty did not recognize mode {}: {error}", mode.value()))
}

fn ghostty_format(terminal: &Terminal<'_, '_>) -> Format {
    let mut encoder = Encoder::new().expect("construct public Ghostty mouse encoder");
    encoder
        .set_options_from_terminal(terminal)
        .set_tracking_mode(TrackingMode::Any)
        .set_size(NORMAL_SIZE);
    let mut event = Event::new().expect("construct public Ghostty mouse event");
    event
        .set_action(Action::Press)
        .set_button(Some(Button::Left))
        .set_position(Position { x: 951.0, y: 951.0 });
    let mut bytes = Vec::new();
    encoder
        .encode_to_vec(&event, &mut bytes)
        .expect("encode Ghostty format probe");
    match bytes.as_slice() {
        b"\x1b[M \x80\x80" => Format::Legacy,
        b"\x1b[<0;96;96M" => Format::Sgr,
        b"\x1b[<0;951;951M" => Format::SgrPixels,
        other => panic!("unexpected Ghostty format bytes {other:?}"),
    }
}

fn mt_format(mut tracking: Tracking) -> Format {
    assert!(tracking.set_mode(1003, true));
    let mut bytes = Vec::with_capacity(32);
    if tracking.sgr_pixels() {
        mt_encode_pixels(
            tracking,
            MtEvent::Press,
            MtButton::Left,
            951,
            951,
            MtMods::default(),
            &mut bytes,
        );
    } else {
        mt_encode(
            tracking,
            MtEvent::Press,
            MtButton::Left,
            95,
            95,
            MtMods::default(),
            &mut bytes,
        );
    }
    match bytes.as_slice() {
        b"\x1b[M \x80\x80" => Format::Legacy,
        b"\x1b[<0;96;96M" => Format::Sgr,
        b"\x1b[<0;951;951M" => Format::SgrPixels,
        other => panic!("unexpected mt-core format bytes {other:?}"),
    }
}

fn lifecycle_cases() -> [LifecycleCase; 11] {
    [
        LifecycleCase {
            name: "constructor",
            input: b"\x1b[?1016$p",
            bits: (false, false),
            replies: b"\x1b[?1016;2$y",
            format: Format::Legacy,
        },
        LifecycleCase {
            name: "set",
            input: b"\x1b[?1003;1016h\x1b[?1016$p",
            bits: (false, true),
            replies: b"\x1b[?1016;1$y",
            format: Format::SgrPixels,
        },
        LifecycleCase {
            name: "repeated-set",
            input: b"\x1b[?1003;1016h\x1b[?1016h\x1b[?1016$p",
            bits: (false, true),
            replies: b"\x1b[?1016;1$y",
            format: Format::SgrPixels,
        },
        LifecycleCase {
            name: "reset",
            input: b"\x1b[?1003;1016h\x1b[?1016l\x1b[?1016$p",
            bits: (false, false),
            replies: b"\x1b[?1016;2$y",
            format: Format::Legacy,
        },
        LifecycleCase {
            name: "repeated-reset",
            input: b"\x1b[?1003;1016l\x1b[?1016l\x1b[?1016$p",
            bits: (false, false),
            replies: b"\x1b[?1016;2$y",
            format: Format::Legacy,
        },
        LifecycleCase {
            name: "ris",
            input: b"\x1b[?1003;1016h\x1bc\x1b[?1016$p",
            bits: (false, false),
            replies: b"\x1b[?1016;2$y",
            format: Format::Legacy,
        },
        LifecycleCase {
            name: "alternate-screen",
            input: b"\x1b[?1003;1016h\x1b[?1049h\x1b[?1049l\x1b[?1016$p",
            bits: (false, true),
            replies: b"\x1b[?1016;1$y",
            format: Format::SgrPixels,
        },
        LifecycleCase {
            name: "1006-then-1016",
            input: b"\x1b[?1003;1006;1016h\x1b[?1006$p\x1b[?1016$p",
            bits: (true, true),
            replies: b"\x1b[?1006;1$y\x1b[?1016;1$y",
            format: Format::SgrPixels,
        },
        LifecycleCase {
            name: "reset-1016-no-fallback",
            input: b"\x1b[?1003;1006;1016h\x1b[?1016l\x1b[?1006$p\x1b[?1016$p",
            bits: (true, false),
            replies: b"\x1b[?1006;1$y\x1b[?1016;2$y",
            format: Format::Legacy,
        },
        LifecycleCase {
            name: "1016-then-1006",
            input: b"\x1b[?1003;1016;1006h\x1b[?1006$p\x1b[?1016$p",
            bits: (true, true),
            replies: b"\x1b[?1006;1$y\x1b[?1016;1$y",
            format: Format::Sgr,
        },
        LifecycleCase {
            name: "reset-1006-no-fallback",
            input: b"\x1b[?1003;1016;1006h\x1b[?1006l\x1b[?1006$p\x1b[?1016$p",
            bits: (false, true),
            replies: b"\x1b[?1006;2$y\x1b[?1016;1$y",
            format: Format::Legacy,
        },
    ]
}

#[test]
fn lifecycle_decrqm_and_1006_precedence_match_through_every_layout() {
    for case in lifecycle_cases() {
        for layout in layouts() {
            let context = format!("{} through {layout:?}", case.name);
            let (mut ghostty, replies) = terminal();
            write_ghostty(&mut ghostty, case.input, layout);
            assert_eq!(
                (
                    mode_state(&ghostty, Mode::SGR_MOUSE),
                    mode_state(&ghostty, Mode::SGR_PIXELS_MOUSE),
                ),
                case.bits,
                "{context}: Ghostty reported bits"
            );
            assert_eq!(*replies.borrow(), case.replies, "{context}: Ghostty DECRQM");
            assert_eq!(
                ghostty_format(&ghostty),
                case.format,
                "{context}: Ghostty format"
            );

            let mut mt = Term::new(500, 500);
            write_mt(&mut mt, case.input, layout);
            assert_eq!(
                (
                    mt.state.mouse.mode(1006).expect("1006 is supported"),
                    mt.state.mouse.mode(1016).expect("1016 is supported"),
                ),
                case.bits,
                "{context}: mt-core reported bits"
            );
            assert_eq!(mt.state.reply, case.replies, "{context}: mt-core DECRQM");
            assert_eq!(
                mt_format(mt.state.mouse),
                case.format,
                "{context}: mt-core format"
            );
        }
    }
}

#[test]
fn press_release_drag_motion_wheel_metrics_and_coordinates_match_ghostty() {
    for layout in layouts() {
        let (mut ghostty, _) = terminal();
        write_ghostty(&mut ghostty, b"\x1b[?1003;1016h", layout);
        let mut mt = Term::new(500, 500);
        write_mt(&mut mt, b"\x1b[?1003;1016h", layout);

        for case in wire_cases() {
            let context = format!("{} through {layout:?}", case.name);
            let ghostty_bytes = ghostty_wire(&ghostty, &case);
            assert_eq!(
                ghostty_bytes, case.expected,
                "{context}: pinned Ghostty bytes"
            );
            assert_eq!(
                mt_wire(mt.state.mouse, &case),
                case.expected,
                "{context}: mt-core bytes or deliberate fail-closed result"
            );
        }
    }
}

#[test]
fn the_same_position_selects_one_based_cells_or_zero_based_pixels() {
    for layout in layouts() {
        let cell_case = WireCase {
            name: "cell-format",
            action: "press",
            button: "left",
            x: 21.25,
            y: 41.75,
            mods: "-",
            any_button_pressed: false,
            size: "normal",
            pixel: Some((21, 42)),
            expected: b"\x1b[<0;3;5M".to_vec(),
        };
        let (mut ghostty, _) = terminal();
        write_ghostty(&mut ghostty, b"\x1b[?1003;1006h", layout);
        assert_eq!(ghostty_wire(&ghostty, &cell_case), cell_case.expected);

        let mut tracking = Tracking::default();
        assert!(tracking.set_mode(1003, true));
        assert!(tracking.set_mode(1006, true));
        let mut bytes = Vec::with_capacity(32);
        assert!(mt_encode(
            tracking,
            MtEvent::Press,
            MtButton::Left,
            2,
            4,
            MtMods::default(),
            &mut bytes,
        ));
        assert_eq!(bytes, cell_case.expected, "1006 through {layout:?}");
    }
}

#[test]
fn mt_core_maximum_pixel_coordinates_do_not_wrap_or_allocate_a_second_format() {
    let mut tracking = Tracking::default();
    assert!(tracking.set_mode(1003, true));
    assert!(tracking.set_mode(1016, true));
    let mut bytes = Vec::with_capacity(32);
    assert!(mt_encode_pixels(
        tracking,
        MtEvent::Press,
        MtButton::Left,
        u32::MAX,
        u32::MAX,
        MtMods::default(),
        &mut bytes,
    ));
    assert_eq!(bytes, b"\x1b[<0;4294967295;4294967295M");
    assert_eq!(std::mem::size_of::<Tracking>(), 2);
}
