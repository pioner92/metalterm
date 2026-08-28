#![cfg(feature = "ghostty")]

use std::cell::RefCell;
use std::rc::Rc;

use libghostty_vt::key::Mods;
use libghostty_vt::mouse::{Action, Button, Encoder, EncoderSize, Event, Position, TrackingMode};
use libghostty_vt::terminal::{Mode, ModeKind, Options, Terminal};
use mt_core::Term;
use mt_core::mouse::{
    Button as MtButton, MouseEvent as MtEvent, MouseModifiers as MtModifiers,
    Tracking as MtTracking, encode as mt_encode,
};

const CORPUS: &str = include_str!("corpus/mouse/state-lifecycle.tsv");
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

#[derive(Debug)]
struct Case<'a> {
    name: &'a str,
    input: Vec<u8>,
    bits: [bool; 6],
    selector: &'a str,
    format: &'a str,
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

fn cases() -> impl Iterator<Item = Case<'static>> {
    CORPUS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next().expect("case name");
            let input = hex_bytes(fields.next().expect("input hex"));
            let bits = std::array::from_fn(|_| fields.next().expect("mode bit") == "1");
            let selector = fields.next().expect("event selector");
            let format = fields.next().expect("format selector");
            assert!(fields.next().is_none(), "extra corpus field in {name}");
            Case {
                name,
                input,
                bits,
                selector,
                format,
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

fn mode_state(terminal: &Terminal<'_, '_>, mode: Mode) -> bool {
    terminal
        .mode(mode)
        .unwrap_or_else(|error| panic!("Ghostty did not recognize mode {}: {error}", mode.value()))
}

fn event(action: Action, button: Option<Button>, mods: Mods) -> Event<'static> {
    let mut event = Event::new().expect("construct public Ghostty mouse event");
    event
        .set_action(action)
        .set_button(button)
        .set_mods(mods)
        .set_position(Position { x: 21.0, y: 41.0 });
    event
}

fn encode_event(
    terminal: &Terminal<'_, '_>,
    action: Action,
    button: Option<Button>,
    mods: Mods,
) -> Vec<u8> {
    let mut encoder = Encoder::new().expect("construct public Ghostty mouse encoder");
    encoder.set_options_from_terminal(terminal).set_size(SIZE);
    let mut out = [0; 64];
    let len = encoder
        .encode(&event(action, button, mods), &mut out)
        .expect("encode through public Ghostty mouse API");
    out[..len].to_vec()
}

fn event_selector(terminal: &Terminal<'_, '_>) -> &'static str {
    if encode_event(terminal, Action::Press, Some(Button::Left), Mods::empty()).is_empty() {
        return "none";
    }
    if encode_event(terminal, Action::Release, Some(Button::Left), Mods::empty()).is_empty() {
        return "x10";
    }
    if !encode_event(terminal, Action::Motion, None, Mods::empty()).is_empty() {
        return "any";
    }
    if !encode_event(terminal, Action::Motion, Some(Button::Left), Mods::empty()).is_empty() {
        return "button";
    }
    "normal"
}

fn format_selector(terminal: &Terminal<'_, '_>) -> (&'static str, Vec<u8>) {
    let mut encoder = Encoder::new().expect("construct public Ghostty mouse encoder");
    encoder
        .set_options_from_terminal(terminal)
        .set_tracking_mode(TrackingMode::Any)
        .set_size(SIZE);
    let mut probe = Event::new().expect("construct format probe event");
    probe
        .set_action(Action::Press)
        .set_button(Some(Button::Left))
        .set_position(Position { x: 951.0, y: 951.0 });
    let mut out = [0; 64];
    let len = encoder
        .encode(&probe, &mut out)
        .expect("encode format probe");
    let bytes = out[..len].to_vec();
    let name = match bytes.as_slice() {
        b"\x1b[M \x80\x80" => "x10",
        b"\x1b[M \xc2\x80\xc2\x80" => "utf8",
        b"\x1b[<0;96;96M" => "sgr",
        other => panic!("unexpected format probe bytes: {other:?}"),
    };
    (name, bytes)
}

fn query_sequence() -> Vec<u8> {
    let mut bytes = Vec::new();
    for mode in [9, 1000, 1001, 1002, 1003, 1005, 1006, 1007] {
        bytes.extend_from_slice(format!("\x1b[?{mode}$p").as_bytes());
    }
    bytes
}

fn expected_replies(bits: [bool; 6]) -> Vec<u8> {
    let [x10, normal, button, any, utf8, sgr] = bits;
    let mut bytes = Vec::new();
    for (mode, status) in [
        (9, if x10 { 1 } else { 2 }),
        (1000, if normal { 1 } else { 2 }),
        (1001, 0),
        (1002, if button { 1 } else { 2 }),
        (1003, if any { 1 } else { 2 }),
        (1005, if utf8 { 1 } else { 2 }),
        (1006, if sgr { 1 } else { 2 }),
        (1007, 1),
    ] {
        bytes.extend_from_slice(format!("\x1b[?{mode};{status}$y").as_bytes());
    }
    bytes
}

fn write_mt_layout(term: &mut Term, bytes: &[u8], layout: Layout) {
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

fn mt_event_selector(tracking: MtTracking) -> &'static str {
    if !tracking.active() {
        "none"
    } else if !tracking.wants(MtEvent::Release) {
        "x10"
    } else if tracking.wants(MtEvent::Motion) {
        "any"
    } else if tracking.wants(MtEvent::Drag) {
        "button"
    } else {
        "normal"
    }
}

fn mt_format_selector(mut tracking: MtTracking) -> (&'static str, Vec<u8>) {
    assert!(tracking.set_mode(1003, true));
    let mut bytes = Vec::with_capacity(32);
    assert!(mt_encode(
        tracking,
        MtEvent::Press,
        MtButton::Left,
        95,
        95,
        MtModifiers::default(),
        &mut bytes,
    ));
    let name = match bytes.as_slice() {
        b"\x1b[M \x80\x80" => "x10",
        b"\x1b[<0;96;96M" => "sgr",
        other => panic!("unexpected mt-core format probe bytes: {other:?}"),
    };
    (name, bytes)
}

fn expected_mt_replies(bits: [bool; 6]) -> Vec<u8> {
    let [x10, normal, button, any, _utf8, sgr] = bits;
    let mut bytes = Vec::new();
    for (mode, status) in [
        (9, if x10 { 1 } else { 2 }),
        (1000, if normal { 1 } else { 2 }),
        (1001, 0),
        (1002, if button { 1 } else { 2 }),
        (1003, if any { 1 } else { 2 }),
        (1005, 0),
        (1006, if sgr { 1 } else { 2 }),
        (1007, 1),
    ] {
        bytes.extend_from_slice(format!("\x1b[?{mode};{status}$y").as_bytes());
    }
    bytes
}

#[test]
fn pinned_ghostty_tracking_bits_and_active_selectors_are_layout_invariant() {
    let modes = [
        Mode::X10_MOUSE,
        Mode::NORMAL_MOUSE,
        Mode::BUTTON_MOUSE,
        Mode::ANY_MOUSE,
        Mode::UTF8_MOUSE,
        Mode::SGR_MOUSE,
    ];
    for case in cases() {
        for layout in layouts() {
            let context = format!("{} through {layout:?}", case.name);
            let (mut terminal, replies) = terminal();
            let mut stream = case.input.clone();
            stream.extend_from_slice(&query_sequence());
            write_layout(&mut terminal, &stream, layout);

            assert_eq!(
                modes.map(|mode| mode_state(&terminal, mode)),
                case.bits,
                "{context}: independent reported mode bits"
            );
            assert_eq!(
                *replies.borrow(),
                expected_replies(case.bits),
                "{context}: exact DECRQM replies"
            );
            assert_eq!(
                event_selector(&terminal),
                case.selector,
                "{context}: active event selector"
            );
            let (format, _) = format_selector(&terminal);
            assert_eq!(format, case.format, "{context}: active format selector");

            // D005 keeps 1005 unsupported in mt-core. DECSTR is also intentionally measured
            // separately: Ghostty preserves mouse state while MetalTerm's established safety
            // reset clears it. Every other lifecycle and exact query reply must agree.
            let mut mt_bits = case.bits;
            mt_bits[4] = false;
            let mut mt_selector = case.selector;
            let mut mt_format = if case.format == "utf8" {
                "x10"
            } else {
                case.format
            };
            if case.name == "decstr" {
                mt_bits = [false; 6];
                mt_selector = "none";
                mt_format = "x10";
            }

            let mut mt = Term::new(120, 50);
            write_mt_layout(&mut mt, &stream, layout);
            assert_eq!(
                [9, 1000, 1002, 1003, 1005, 1006].map(|mode| mt
                    .state
                    .mouse
                    .mode(mode)
                    .unwrap_or(false)),
                mt_bits,
                "{context}: mt-core independent reported mode bits"
            );
            assert_eq!(
                mt.state.reply,
                expected_mt_replies(mt_bits),
                "{context}: mt-core exact DECRQM replies"
            );
            assert_eq!(
                mt_event_selector(mt.state.mouse),
                mt_selector,
                "{context}: mt-core active event selector"
            );
            assert_eq!(
                mt_format_selector(mt.state.mouse).0,
                mt_format,
                "{context}: mt-core active format selector"
            );
        }
    }
}

#[test]
fn mode_1001_is_explicitly_unknown_to_pinned_ghostty() {
    let mode = Mode::new(1001, ModeKind::Dec);
    for layout in layouts() {
        let (mut terminal, replies) = terminal();
        assert!(
            terminal.mode(mode).is_err(),
            "{layout:?}: public mode lookup"
        );
        write_layout(&mut terminal, b"\x1b[?1001$p", layout);
        assert_eq!(*replies.borrow(), b"\x1b[?1001;0$y", "{layout:?}");
    }
}

#[test]
fn sgr_1006_existing_wire_bytes_are_pinned() {
    for layout in layouts() {
        let (mut terminal, _) = terminal();
        write_layout(&mut terminal, b"\x1b[?1003;1006h", layout);
        assert_eq!(
            encode_event(
                &terminal,
                Action::Press,
                Some(Button::Left),
                Mods::SHIFT | Mods::CTRL,
            ),
            b"\x1b[<20;3;5M",
            "press through {layout:?}"
        );
        assert_eq!(
            encode_event(
                &terminal,
                Action::Release,
                Some(Button::Right),
                Mods::empty(),
            ),
            b"\x1b[<2;3;5m",
            "release through {layout:?}"
        );
        assert_eq!(
            encode_event(&terminal, Action::Motion, None, Mods::empty()),
            b"\x1b[<35;3;5M",
            "no-button motion through {layout:?}"
        );

        let mut tracking = MtTracking::default();
        assert!(tracking.set_mode(1003, true));
        assert!(tracking.set_mode(1006, true));
        let mut bytes = Vec::with_capacity(32);
        assert!(mt_encode(
            tracking,
            MtEvent::Press,
            MtButton::Left,
            2,
            4,
            MtModifiers {
                shift: true,
                control: true,
                alt: false,
            },
            &mut bytes,
        ));
        assert_eq!(bytes, b"\x1b[<20;3;5M", "mt-core press through {layout:?}");
    }
}
