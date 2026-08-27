use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use mt_core::mouse::{
    Button, MouseEvent, MouseModifiers, Tracking, encode, encode_pixels, encode_pixels_signed,
};

const PERF_OPS: usize = 2_000_000;
const ALLOCATION_OPS: usize = 50_000;
#[cfg(feature = "ghostty")]
const CORPUS: &str = include_str!("corpus/mouse/edge-cases/encoder.tsv");

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static REQUESTED_BYTES: AtomicUsize = AtomicUsize::new(0);

struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        REQUESTED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        REQUESTED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy, Debug)]
enum Axis {
    Rejected,
    CellPress,
    CellRelease,
    CellDrag,
    CellMotion,
    VerticalWheel,
    Pixel,
    ExtraButton,
    HorizontalWheel,
    SignedPixel,
}

impl Axis {
    const ALL: [Self; 10] = [
        Self::Rejected,
        Self::CellPress,
        Self::CellRelease,
        Self::CellDrag,
        Self::CellMotion,
        Self::VerticalWheel,
        Self::Pixel,
        Self::ExtraButton,
        Self::HorizontalWheel,
        Self::SignedPixel,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Rejected => "tracking_disabled",
            Self::CellPress => "sgr_cell_press",
            Self::CellRelease => "sgr_cell_release",
            Self::CellDrag => "sgr_cell_drag",
            Self::CellMotion => "sgr_cell_motion",
            Self::VerticalWheel => "sgr_vertical_wheel",
            Self::Pixel => "sgr_pixel_in_range",
            Self::ExtraButton => "sgr_extra_button",
            Self::HorizontalWheel => "sgr_horizontal_wheel",
            Self::SignedPixel => "sgr_pixel_signed_outside",
        }
    }
}

fn tracking(modes: &[u16]) -> Tracking {
    let mut tracking = Tracking::default();
    for &mode in modes {
        assert!(tracking.set_mode(mode, true));
    }
    tracking
}

#[inline(never)]
fn run_axis(axis: Axis, count: usize, out: &mut Vec<u8>) {
    let quiet = Tracking::default();
    let cell = tracking(&[1003, 1006]);
    let pixel = tracking(&[1003, 1016]);
    for iteration in 0..count {
        out.clear();
        let sent = match axis {
            Axis::Rejected => encode(
                black_box(quiet),
                MouseEvent::Press,
                Button::Left,
                41,
                7,
                MouseModifiers::default(),
                out,
            ),
            Axis::CellPress => encode(
                black_box(cell),
                MouseEvent::Press,
                Button::Left,
                41,
                7,
                MouseModifiers::default(),
                out,
            ),
            Axis::CellRelease => encode(
                black_box(cell),
                MouseEvent::Release,
                Button::Right,
                640,
                359,
                MouseModifiers::default(),
                out,
            ),
            Axis::CellDrag => encode(
                black_box(cell),
                MouseEvent::Drag,
                Button::Left,
                640,
                359,
                MouseModifiers {
                    shift: true,
                    alt: false,
                    control: true,
                },
                out,
            ),
            Axis::CellMotion => encode(
                black_box(cell),
                MouseEvent::Motion,
                Button::Left,
                640,
                359,
                MouseModifiers::default(),
                out,
            ),
            Axis::VerticalWheel => encode(
                black_box(cell),
                MouseEvent::Wheel,
                if iteration & 1 == 0 {
                    Button::WheelUp
                } else {
                    Button::WheelDown
                },
                41,
                7,
                MouseModifiers::default(),
                out,
            ),
            Axis::Pixel => encode_pixels(
                black_box(pixel),
                MouseEvent::Release,
                Button::Right,
                12_799,
                7_199,
                MouseModifiers {
                    shift: false,
                    alt: true,
                    control: false,
                },
                out,
            ),
            Axis::ExtraButton => encode(
                black_box(cell),
                MouseEvent::Press,
                if iteration & 1 == 0 {
                    Button::Back
                } else {
                    Button::Forward
                },
                41,
                7,
                MouseModifiers::default(),
                out,
            ),
            Axis::HorizontalWheel => encode(
                black_box(cell),
                MouseEvent::Wheel,
                if iteration & 1 == 0 {
                    Button::WheelRight
                } else {
                    Button::WheelLeft
                },
                41,
                7,
                MouseModifiers::default(),
                out,
            ),
            Axis::SignedPixel => encode_pixels_signed(
                black_box(pixel),
                MouseEvent::Release,
                Button::Right,
                -1,
                7_199,
                MouseModifiers {
                    shift: false,
                    alt: true,
                    control: false,
                },
                out,
            ),
        };
        black_box(sent);
    }
    black_box(out.len());
}

fn allocations() -> (usize, usize) {
    (
        ALLOCATIONS.load(Ordering::Relaxed),
        REQUESTED_BYTES.load(Ordering::Relaxed),
    )
}

fn measure_allocations(axis: Axis, out: &mut Vec<u8>) -> (usize, usize) {
    let before = allocations();
    run_axis(axis, ALLOCATION_OPS, out);
    let after = allocations();
    (after.0 - before.0, after.1 - before.1)
}

fn measure_ns(axis: Axis, out: &mut Vec<u8>) -> f64 {
    let started = Instant::now();
    run_axis(axis, PERF_OPS, out);
    started.elapsed().as_secs_f64() * 1_000_000_000.0 / PERF_OPS as f64
}

#[cfg(target_os = "macos")]
fn rss_bytes() -> (u64, u64) {
    #[repr(C)]
    struct TimeValue {
        seconds: i32,
        microseconds: i32,
    }

    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: TimeValue,
        system_time: TimeValue,
        policy: i32,
        suspend_count: i32,
    }

    #[repr(C)]
    struct TimeVal {
        seconds: i64,
        microseconds: i64,
    }

    #[repr(C)]
    struct RUsage {
        user_time: TimeVal,
        system_time: TimeVal,
        max_rss: i64,
        counters: [i64; 13],
    }

    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: i32,
            task_info_out: *mut i32,
            task_info_count: *mut u32,
        ) -> i32;
        fn getrusage(who: i32, usage: *mut RUsage) -> i32;
    }

    const MACH_TASK_BASIC_INFO_64: i32 = 5;
    let mut info = MachTaskBasicInfo {
        virtual_size: 0,
        resident_size: 0,
        resident_size_max: 0,
        user_time: TimeValue {
            seconds: 0,
            microseconds: 0,
        },
        system_time: TimeValue {
            seconds: 0,
            microseconds: 0,
        },
        policy: 0,
        suspend_count: 0,
    };
    let mut count = (size_of::<MachTaskBasicInfo>() / size_of::<u32>()) as u32;
    let result = unsafe {
        task_info(
            mach_task_self(),
            MACH_TASK_BASIC_INFO_64,
            std::ptr::from_mut(&mut info).cast(),
            &mut count,
        )
    };
    assert_eq!(result, 0, "mach task_info failed");

    let mut usage = RUsage {
        user_time: TimeVal {
            seconds: 0,
            microseconds: 0,
        },
        system_time: TimeVal {
            seconds: 0,
            microseconds: 0,
        },
        max_rss: 0,
        counters: [0; 13],
    };
    let result = unsafe { getrusage(0, &raw mut usage) };
    assert_eq!(result, 0, "getrusage failed");
    (
        info.resident_size,
        u64::try_from(usage.max_rss).expect("peak RSS is non-negative"),
    )
}

#[cfg(not(target_os = "macos"))]
fn rss_bytes() -> (u64, u64) {
    (0, 0)
}

#[test]
#[cfg_attr(debug_assertions, ignore = "release-only S082 performance measurement")]
fn mouse_edge_release_performance_sample() {
    let cold = rss_bytes();
    let mut out = Vec::with_capacity(64);
    for axis in Axis::ALL {
        run_axis(axis, 100_000, &mut out);
    }
    let steady = rss_bytes();

    for axis in Axis::ALL {
        let allocation = measure_allocations(axis, &mut out);
        assert_eq!(allocation, (0, 0), "{} allocated", axis.name());
        println!("s082_{}_allocations={allocation:?}", axis.name());
    }
    for axis in Axis::ALL {
        println!(
            "s082_{}_ns_per_op={:.9}",
            axis.name(),
            measure_ns(axis, &mut out)
        );
    }

    let peak = rss_bytes();
    assert_eq!(size_of::<Tracking>(), 2);
    assert_eq!(size_of::<Button>(), 1);
    assert_eq!(size_of::<MouseEvent>(), 1);
    assert_eq!(size_of::<MouseModifiers>(), 3);
    println!("s082_rss_cold_bytes={}", cold.0);
    println!("s082_rss_cold_peak_bytes={}", cold.1);
    println!("s082_rss_steady_bytes={}", steady.0);
    println!("s082_rss_steady_peak_bytes={}", steady.1);
    println!("s082_rss_final_bytes={}", peak.0);
    println!("s082_rss_peak_bytes={}", peak.1);
    println!("s082_size_Tracking={}", size_of::<Tracking>());
    println!("s082_size_Button={}", size_of::<Button>());
    println!("s082_size_MouseEvent={}", size_of::<MouseEvent>());
    println!("s082_size_MouseModifiers={}", size_of::<MouseModifiers>());
}

#[cfg(feature = "ghostty")]
mod ghostty {
    use std::cell::RefCell;
    use std::rc::Rc;

    use libghostty_vt::key::Mods;
    use libghostty_vt::mouse::{Action, Button, Encoder, EncoderSize, Event, Position};
    use libghostty_vt::terminal::{Options, Terminal};
    use mt_core::mouse::{
        Button as MtButton, MouseEvent as MtEvent, MouseModifiers as MtModifiers,
        Tracking as MtTracking, encode as mt_encode, encode_pixels_signed as mt_encode_pixels,
    };

    use super::CORPUS;

    #[derive(Clone, Copy, Debug)]
    enum Layout {
        Whole,
        Byte,
        Split(usize),
    }

    #[derive(Debug)]
    struct Case<'a> {
        name: &'a str,
        profile: &'a str,
        format: &'a str,
        tracking: &'a str,
        action: &'a str,
        button: &'a str,
        x: f32,
        y: f32,
        any_pressed: bool,
        size: EncoderSize,
        mods: &'a str,
        expected: Vec<u8>,
    }

    fn hex_bytes(hex: &str) -> Vec<u8> {
        if hex == "-" {
            return Vec::new();
        }
        let mut pairs = hex.as_bytes().chunks_exact(2);
        let result = pairs
            .by_ref()
            .map(|pair| {
                u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII hex"), 16)
                    .expect("valid corpus hex")
            })
            .collect();
        assert!(pairs.remainder().is_empty(), "odd corpus hex length");
        result
    }

    fn cases() -> impl Iterator<Item = Case<'static>> {
        CORPUS
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let mut fields = line.split('\t');
                let name = fields.next().expect("name");
                let profile = fields.next().expect("profile");
                let format = fields.next().expect("format");
                let tracking = fields.next().expect("tracking");
                let action = fields.next().expect("action");
                let button = fields.next().expect("button");
                let x = fields.next().expect("x").parse().expect("x is f32");
                let y = fields.next().expect("y").parse().expect("y is f32");
                let any_pressed = fields.next().expect("any pressed") == "1";
                let screen_width = fields.next().expect("screen width").parse().expect("u32");
                let screen_height = fields.next().expect("screen height").parse().expect("u32");
                let cell_width = fields.next().expect("cell width").parse().expect("u32");
                let cell_height = fields.next().expect("cell height").parse().expect("u32");
                let padding_top = fields.next().expect("padding top").parse().expect("u32");
                let padding_bottom = fields.next().expect("padding bottom").parse().expect("u32");
                let padding_right = fields.next().expect("padding right").parse().expect("u32");
                let padding_left = fields.next().expect("padding left").parse().expect("u32");
                let mods = fields.next().expect("mods");
                let expected = hex_bytes(fields.next().expect("expected"));
                assert!(fields.next().is_none(), "extra field in {name}");
                Case {
                    name,
                    profile,
                    format,
                    tracking,
                    action,
                    button,
                    x,
                    y,
                    any_pressed,
                    size: EncoderSize {
                        screen_width,
                        screen_height,
                        cell_width,
                        cell_height,
                        padding_top,
                        padding_bottom,
                        padding_right,
                        padding_left,
                    },
                    mods,
                    expected,
                }
            })
    }

    fn mode_stream(case: &Case<'_>) -> Vec<u8> {
        let tracking = match case.tracking {
            "normal" => 1000,
            "button" => 1002,
            "any" => 1003,
            other => panic!("unknown tracking {other}"),
        };
        let format = match case.format {
            "cell" => 1006,
            "pixel" => 1016,
            other => panic!("unknown format {other}"),
        };
        format!("\x1b[?{tracking};{format}h").into_bytes()
    }

    fn terminal() -> Terminal<'static, 'static> {
        let replies = Rc::new(RefCell::new(Vec::new()));
        let mut terminal = Terminal::new(Options {
            cols: 80,
            rows: 24,
            max_scrollback: 0,
        })
        .expect("construct pinned Ghostty terminal");
        terminal
            .on_pty_write({
                let replies = Rc::clone(&replies);
                move |_terminal, bytes| replies.borrow_mut().extend_from_slice(bytes)
            })
            .expect("install PTY reply capture");
        terminal
    }

    fn write_layout(terminal: &mut Terminal<'_, '_>, bytes: &[u8], layout: Layout) {
        match layout {
            Layout::Whole => terminal.vt_write(bytes),
            Layout::Byte => {
                for byte in bytes {
                    terminal.vt_write(std::slice::from_ref(byte));
                }
            }
            Layout::Split(split) => {
                terminal.vt_write(&bytes[..split]);
                terminal.vt_write(&bytes[split..]);
            }
        }
    }

    fn button(name: &str) -> Option<Button> {
        match name {
            "-" => None,
            "left" => Some(Button::Left),
            "right" => Some(Button::Right),
            "middle" => Some(Button::Middle),
            "four" => Some(Button::Four),
            "five" => Some(Button::Five),
            "six" => Some(Button::Six),
            "seven" => Some(Button::Seven),
            "eight" => Some(Button::Eight),
            "nine" => Some(Button::Nine),
            "ten" => Some(Button::Ten),
            "eleven" => Some(Button::Eleven),
            other => panic!("unknown button {other}"),
        }
    }

    fn action(name: &str) -> Action {
        match name {
            "press" => Action::Press,
            "release" => Action::Release,
            "motion" => Action::Motion,
            other => panic!("unknown action {other}"),
        }
    }

    fn mods(name: &str) -> Mods {
        name.split('+').fold(Mods::empty(), |mods, name| {
            mods | match name {
                "-" => Mods::empty(),
                "shift" => Mods::SHIFT,
                "alt" => Mods::ALT,
                "ctrl" => Mods::CTRL,
                other => panic!("unknown modifier {other}"),
            }
        })
    }

    fn encode_case(case: &Case<'_>, layout: Layout) -> Vec<u8> {
        let stream = mode_stream(case);
        let mut terminal = terminal();
        write_layout(&mut terminal, &stream, layout);
        let mut encoder = Encoder::new().expect("construct public Ghostty mouse encoder");
        encoder
            .set_options_from_terminal(&terminal)
            .set_size(case.size)
            .set_any_button_pressed(case.any_pressed);
        let mut event = Event::new().expect("construct public Ghostty mouse event");
        event
            .set_action(action(case.action))
            .set_button(button(case.button))
            .set_mods(mods(case.mods))
            .set_position(Position {
                x: case.x,
                y: case.y,
            });
        let mut out = Vec::with_capacity(64);
        encoder
            .encode_to_vec(&event, &mut out)
            .expect("encode through public Ghostty API");
        out
    }

    fn mt_button(name: &str) -> Option<MtButton> {
        match name {
            "-" | "ten" | "eleven" => None,
            "left" => Some(MtButton::Left),
            "right" => Some(MtButton::Right),
            "middle" => Some(MtButton::Middle),
            "four" => Some(MtButton::WheelUp),
            "five" => Some(MtButton::WheelDown),
            "six" => Some(MtButton::WheelRight),
            "seven" => Some(MtButton::WheelLeft),
            "eight" => Some(MtButton::Back),
            "nine" => Some(MtButton::Forward),
            other => panic!("unknown mt-core button {other}"),
        }
    }

    fn mt_mods(name: &str) -> MtModifiers {
        let mut result = MtModifiers::default();
        for modifier in name.split('+') {
            match modifier {
                "-" => {}
                "shift" => result.shift = true,
                "alt" => result.alt = true,
                "ctrl" => result.control = true,
                other => panic!("unknown mt-core modifier {other}"),
            }
        }
        result
    }

    fn mt_kind(case: &Case<'_>) -> MtEvent {
        match case.action {
            "release" => MtEvent::Release,
            "motion" if case.button == "-" => MtEvent::Motion,
            "motion" => MtEvent::Drag,
            "press" if matches!(case.button, "four" | "five" | "six" | "seven") => MtEvent::Wheel,
            "press" => MtEvent::Press,
            other => panic!("unknown mt-core action {other}"),
        }
    }

    fn mt_encode_case(case: &Case<'_>) -> Vec<u8> {
        let mut tracking = MtTracking::default();
        assert!(tracking.set_mode(
            match case.tracking {
                "normal" => 1000,
                "button" => 1002,
                "any" => 1003,
                other => panic!("unknown mt-core tracking {other}"),
            },
            true,
        ));
        assert!(tracking.set_mode(if case.format == "pixel" { 1016 } else { 1006 }, true));

        let outside = case.x < 0.0
            || case.y < 0.0
            || case.x > case.size.screen_width as f32
            || case.y > case.size.screen_height as f32;
        let held_motion = matches!(case.tracking, "button" | "any") && case.any_pressed;
        if case.action != "release" && outside && !held_motion {
            return Vec::new();
        }

        let kind = mt_kind(case);
        let button = mt_button(case.button);
        if button.is_none() && kind != MtEvent::Motion {
            return Vec::new();
        }
        let button = button.unwrap_or(MtButton::Left);
        let modifiers = mt_mods(case.mods);
        let mut out = Vec::with_capacity(64);
        if case.format == "pixel" {
            let x = (case.x - case.size.padding_left as f32).round() as i32;
            let y = (case.y - case.size.padding_top as f32).round() as i32;
            mt_encode_pixels(tracking, kind, button, x, y, modifiers, &mut out);
        } else {
            let cols = (case.size.screen_width / case.size.cell_width).max(1);
            let rows = (case.size.screen_height / case.size.cell_height).max(1);
            let col = ((case.x - case.size.padding_left as f32) / case.size.cell_width as f32)
                .floor()
                .clamp(0.0, (cols - 1) as f32) as u16;
            let row = ((case.y - case.size.padding_top as f32) / case.size.cell_height as f32)
                .floor()
                .clamp(0.0, (rows - 1) as f32) as u16;
            mt_encode(tracking, kind, button, col, row, modifiers, &mut out);
        }
        out
    }

    #[test]
    fn pinned_ghostty_edge_corpus_matches_whole_byte_and_every_split() {
        for case in cases() {
            let stream = mode_stream(&case);
            let layouts = [Layout::Whole, Layout::Byte]
                .into_iter()
                .chain((1..stream.len()).map(Layout::Split));
            for layout in layouts {
                assert_eq!(
                    encode_case(&case, layout),
                    case.expected,
                    "{} ({}) through {layout:?}",
                    case.name,
                    case.profile,
                );
                assert_eq!(
                    mt_encode_case(&case),
                    case.expected,
                    "mt-core {} ({}) against pinned Ghostty through {layout:?}",
                    case.name,
                    case.profile,
                );
            }
        }
    }

    #[test]
    fn pinned_encoder_uses_fresh_resize_and_padding_geometry() {
        let mut terminal = terminal();
        terminal.vt_write(b"\x1b[?1003;1006h");
        let mut encoder = Encoder::new().expect("construct public Ghostty mouse encoder");
        encoder.set_options_from_terminal(&terminal);
        let mut event = Event::new().expect("construct public Ghostty mouse event");
        event
            .set_action(Action::Press)
            .set_button(Some(Button::Left))
            .set_position(Position { x: 25.0, y: 25.0 });
        let size = EncoderSize {
            screen_width: 100,
            screen_height: 80,
            cell_width: 10,
            cell_height: 10,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        };
        let mut out = Vec::with_capacity(64);
        encoder
            .set_size(size)
            .encode_to_vec(&event, &mut out)
            .unwrap();
        assert_eq!(out, b"\x1b[<0;3;3M");

        out.clear();
        encoder
            .set_size(EncoderSize {
                cell_width: 5,
                cell_height: 5,
                padding_left: 5,
                padding_top: 5,
                ..size
            })
            .encode_to_vec(&event, &mut out)
            .unwrap();
        assert_eq!(out, b"\x1b[<0;5;5M");

        out.clear();
        encoder
            .set_size(size)
            .encode_to_vec(&event, &mut out)
            .unwrap();
        assert_eq!(out, b"\x1b[<0;3;3M", "restored geometry must not be stale");
    }
}
