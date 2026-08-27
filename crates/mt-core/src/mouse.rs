//! Mouse reporting: what the terminal sends the child when a program asks to see the
//! pointer.
//!
//! Tracking mode bits and the event selector are deliberately different state:
//!
//! * **9** — X10, the original protocol: a press, and nothing else. No release, no
//!   motion, no modifier bits. Still asked for by `mc` and other programs written
//!   against the 1980s protocol, and it is the one mode that makes `wants` more than a
//!   restatement of `active`.
//! * **1000** — report presses and releases.
//! * **1002** — the above plus motion, but only while a button is held. This is what
//!   `vim`'s visual drag and `tmux`'s pane resize use.
//! * **1003** — report all motion, even with no button held.
//! * **1006** — SGR encoding. Without it a coordinate is a byte with an offset of 32,
//!   which cannot express a column past 223; with it the report is decimal text and
//!   the limit is gone. Every program that asks for 1002 asks for 1006 too.
//! * **1016** — the same SGR envelope and button semantics, with grid-relative device
//!   pixels in place of one-based cells.
//!
//! Reporting suppresses the terminal's own selection and scrollback gestures, which is
//! why `Tracking::wants` is asked before anything else is done with a pointer event.

const MODE_X10: u16 = 1 << 0;
const MODE_NORMAL: u16 = 1 << 1;
const MODE_BUTTON: u16 = 1 << 2;
const MODE_ANY: u16 = 1 << 3;
const MODE_SGR: u16 = 1 << 4;
const MODE_SGR_PIXELS: u16 = 1 << 5;
const EVENT_SHIFT: u32 = 6;
const EVENT_MASK: u16 = 0b111 << EVENT_SHIFT;
const FORMAT_SHIFT: u32 = 9;
const FORMAT_MASK: u16 = 0b11 << FORMAT_SHIFT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
enum EventMode {
    None = 0,
    X10 = 1,
    Normal = 2,
    Button = 3,
    Any = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
enum Format {
    Sgr = 1,
    SgrPixels = 2,
}

/// The child's reported mouse mode bits plus the last-selected event and format.
///
/// Ghostty exposes 9/1000/1002/1003 as independent DECRQM bits, but outbound encoding uses
/// the most recent set operation as one mutually-exclusive selector. A reset of any owned
/// tracking mode selects `None`; it never falls back to another still-set reported bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tracking(u16);

impl Tracking {
    /// Whether the child wants pointer events at all. False is the overwhelmingly
    /// common case, and it is what leaves selection and wheel-scrolling to the terminal.
    ///
    /// X10 counts. A program running mode 9 owns the pointer as fully as one running
    /// 1000 does — it will never see a release, but the terminal must still not start a
    /// selection under it — which is why this is the wrong question to ask about any
    /// *particular* event. That is [`Self::wants`], and the two stopped being the same
    /// function the moment X10 existed.
    pub const fn active(self) -> bool {
        self.0 & EVENT_MASK != 0
    }

    /// Whether this particular event is wanted.
    #[inline(always)]
    pub const fn wants(self, kind: MouseEvent) -> bool {
        match (self.event_mode(), kind) {
            (EventMode::None, _) => false,
            (EventMode::X10, MouseEvent::Press) => true,
            (EventMode::X10, _) => false,
            (EventMode::Normal, MouseEvent::Press | MouseEvent::Release | MouseEvent::Wheel) => {
                true
            }
            (EventMode::Normal, _) => false,
            (EventMode::Button, MouseEvent::Motion) => false,
            (EventMode::Button, _) => true,
            (EventMode::Any, _) => true,
        }
    }

    /// Whether X10 is the only reporting the child asked for — the case whose button
    /// byte carries no modifier bits.
    ///
    /// X10's byte is `32 + button`, full stop: there is nowhere to put shift or control,
    /// and setting those bits anyway makes the child decode a shift-click as button 3.
    /// A child that also asked for 1000 or above is not in this case and gets the
    /// modern encoding, modifiers and all.
    const fn x10_only(self) -> bool {
        matches!(self.event_mode(), EventMode::X10)
    }

    /// Applies a DECSET/DECRST. Returns false for a code this does not own.
    pub const fn set_mode(&mut self, code: u16, on: bool) -> bool {
        let (bit, selector) = match code {
            9 => (MODE_X10, EventMode::X10 as u16),
            1000 => (MODE_NORMAL, EventMode::Normal as u16),
            1002 => (MODE_BUTTON, EventMode::Button as u16),
            1003 => (MODE_ANY, EventMode::Any as u16),
            1006 => {
                if on {
                    self.0 =
                        (self.0 | MODE_SGR) & !FORMAT_MASK | ((Format::Sgr as u16) << FORMAT_SHIFT);
                } else {
                    self.0 &= !(MODE_SGR | FORMAT_MASK);
                }
                return true;
            }
            1016 => {
                if on {
                    self.0 = (self.0 | MODE_SGR_PIXELS) & !FORMAT_MASK
                        | ((Format::SgrPixels as u16) << FORMAT_SHIFT);
                } else {
                    self.0 &= !(MODE_SGR_PIXELS | FORMAT_MASK);
                }
                return true;
            }
            _ => return false,
        };
        if on {
            self.0 = (self.0 | bit) & !EVENT_MASK | (selector << EVENT_SHIFT);
        } else {
            self.0 &= !(bit | EVENT_MASK);
        }
        true
    }

    /// Returns the independently reported DECRQM bit, or `None` for an unsupported mode.
    pub const fn mode(self, code: u16) -> Option<bool> {
        let bit = match code {
            9 => MODE_X10,
            1000 => MODE_NORMAL,
            1002 => MODE_BUTTON,
            1003 => MODE_ANY,
            1006 => MODE_SGR,
            1016 => MODE_SGR_PIXELS,
            _ => return None,
        };
        Some(self.0 & bit != 0)
    }

    const fn event_mode(self) -> EventMode {
        match (self.0 & EVENT_MASK) >> EVENT_SHIFT {
            1 => EventMode::X10,
            2 => EventMode::Normal,
            3 => EventMode::Button,
            4 => EventMode::Any,
            _ => EventMode::None,
        }
    }

    /// Whether the active format needs grid-relative device pixels from the host.
    pub const fn sgr_pixels(self) -> bool {
        self.0 & FORMAT_MASK == (Format::SgrPixels as u16) << FORMAT_SHIFT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEvent {
    Press,
    Release,
    /// Motion with a button held.
    Drag,
    /// Motion with no button held.
    Motion,
    Wheel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Button {
    Left = 0,
    Middle = 1,
    Right = 2,
    WheelUp = 64,
    WheelDown = 65,
    WheelRight = 66,
    WheelLeft = 67,
    Back = 128,
    Forward = 129,
}

impl Button {
    /// The button's bits in the report's button byte.
    const fn code(self) -> u8 {
        self as u8
    }

    const fn x10(self) -> bool {
        matches!(self, Self::Left | Self::Middle | Self::Right)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MouseModifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

impl MouseModifiers {
    const fn bits(self) -> u8 {
        (self.shift as u8) * 4 + (self.alt as u8) * 8 + (self.control as u8) * 16
    }
}

/// The largest 1-based coordinate the original encoding can name.
///
/// Coordinates go out as `32 + n` in one byte, so `n` tops out at 223. The wire value
/// is 1-based, which makes the largest usable 0-based column 222. Past it the byte
/// would wrap and put the click somewhere else entirely, so nothing is sent — a program
/// survives a missing report far better than a wrong one. This limit is why 1006 exists.
pub const LEGACY_MAX: u16 = 223;

/// Encodes one pointer event, or `None` when the child did not ask for it.
///
/// `col` and `row` are 0-based; the wire format is 1-based.
#[inline(always)]
pub fn encode(
    tracking: Tracking,
    kind: MouseEvent,
    button: Button,
    col: u16,
    row: u16,
    modifiers: MouseModifiers,
    out: &mut Vec<u8>,
) -> bool {
    if !tracking.wants(kind) {
        return false;
    }
    encode_tracked(tracking, kind, button, col, row, modifiers, out)
}

#[inline(never)]
fn encode_tracked(
    tracking: Tracking,
    kind: MouseEvent,
    button: Button,
    col: u16,
    row: u16,
    modifiers: MouseModifiers,
    out: &mut Vec<u8>,
) -> bool {
    // X10 alone has no modifier bits to set — see `Tracking::x10_only`.
    let modifiers = if tracking.x10_only() {
        if kind != MouseEvent::Motion && !button.x10() {
            return false;
        }
        MouseModifiers::default()
    } else {
        modifiers
    };
    // Xterm uses button 3 for motion with no button held. Treating the placeholder
    // `Button::Left` as real would turn every DECSET 1003 hover into a button-1 drag.
    let base = if kind == MouseEvent::Motion {
        3
    } else {
        button.code()
    };
    let mut code = base + modifiers.bits();
    if matches!(kind, MouseEvent::Drag | MouseEvent::Motion) {
        // Bit 5 marks a motion report.
        code += 32;
    }

    if tracking.0 & FORMAT_MASK == (Format::Sgr as u16) << FORMAT_SHIFT {
        // `CSI < code ; col ; row M` for a press, `m` for a release. The final letter is
        // what makes the release's button knowable, which the original encoding cannot
        // express at all.
        let final_byte = if kind == MouseEvent::Release {
            b'm'
        } else {
            b'M'
        };
        out.extend_from_slice(b"\x1b[<");
        push_decimal(out, u32::from(code));
        out.push(b';');
        push_decimal(out, u32::from(col) + 1);
        out.push(b';');
        push_decimal(out, u32::from(row) + 1);
        out.push(final_byte);
        return true;
    }
    // Pixel coordinates are deliberately a separate entry point. A cell-only caller
    // cannot silently turn 1016 into 1006 or legacy bytes.
    if tracking.sgr_pixels() {
        return false;
    }

    // The original encoding cannot name a release's button, so every release is 3.
    let code = if kind == MouseEvent::Release {
        3 + modifiers.bits()
    } else {
        code
    };
    if col + 1 > LEGACY_MAX || row + 1 > LEGACY_MAX {
        return false;
    }
    out.extend_from_slice(b"\x1b[M");
    out.push(32 + code);
    out.push(32 + (col + 1) as u8);
    out.push(32 + (row + 1) as u8);
    true
}

/// Encodes one SGR-pixel event from grid-relative device pixels.
///
/// Unlike cell coordinates, pinned Ghostty sends pixels as zero-based rounded device
/// coordinates: the host performs the one geometry conversion and this function writes the
/// integers verbatim. A caller without valid pixel metrics must not call this entry point.
#[inline]
pub fn encode_pixels(
    tracking: Tracking,
    kind: MouseEvent,
    button: Button,
    x: u32,
    y: u32,
    modifiers: MouseModifiers,
    out: &mut Vec<u8>,
) -> bool {
    encode_pixels_inner(tracking, kind, button, x, y, modifiers, out)
}

/// Encodes one SGR-pixel event from signed grid-relative device pixels.
///
/// A pointer can leave the viewport while a held button still owns motion or its release.
/// Pinned Ghostty keeps those terminal-space coordinates signed and writes them verbatim;
/// this entry point preserves that domain without weakening [`encode_pixels`]'s full-`u32`
/// contract.
#[inline]
pub fn encode_pixels_signed(
    tracking: Tracking,
    kind: MouseEvent,
    button: Button,
    x: i32,
    y: i32,
    modifiers: MouseModifiers,
    out: &mut Vec<u8>,
) -> bool {
    encode_pixels_inner(tracking, kind, button, x, y, modifiers, out)
}

trait PixelCoordinate: Copy {
    fn push(self, out: &mut Vec<u8>);
}

impl PixelCoordinate for u32 {
    #[inline(always)]
    fn push(self, out: &mut Vec<u8>) {
        push_decimal(out, self);
    }
}

impl PixelCoordinate for i32 {
    #[inline(always)]
    fn push(self, out: &mut Vec<u8>) {
        if self < 0 {
            out.push(b'-');
            push_decimal(out, self.unsigned_abs());
        } else {
            push_decimal(out, self as u32);
        }
    }
}

#[inline(always)]
fn encode_pixels_inner<C: PixelCoordinate>(
    tracking: Tracking,
    kind: MouseEvent,
    button: Button,
    x: C,
    y: C,
    modifiers: MouseModifiers,
    out: &mut Vec<u8>,
) -> bool {
    if !tracking.wants(kind) || !tracking.sgr_pixels() {
        return false;
    }
    let modifiers = if tracking.x10_only() {
        if kind != MouseEvent::Motion && !button.x10() {
            return false;
        }
        MouseModifiers::default()
    } else {
        modifiers
    };
    let base = if kind == MouseEvent::Motion {
        3
    } else {
        button.code()
    };
    let mut code = base + modifiers.bits();
    if matches!(kind, MouseEvent::Drag | MouseEvent::Motion) {
        code += 32;
    }
    let final_byte = if kind == MouseEvent::Release {
        b'm'
    } else {
        b'M'
    };
    out.extend_from_slice(b"\x1b[<");
    push_decimal(out, u32::from(code));
    out.push(b';');
    x.push(out);
    out.push(b';');
    y.push(out);
    out.push(final_byte);
    true
}

#[inline(always)]
fn push_decimal(out: &mut Vec<u8>, mut value: u32) {
    if value < 10 {
        out.push(b'0' + value as u8);
        return;
    }
    if value < 100 {
        out.push(b'0' + (value / 10) as u8);
        out.push(b'0' + (value % 10) as u8);
        return;
    }
    if value < 1_000 {
        out.push(b'0' + (value / 100) as u8);
        out.push(b'0' + (value / 10 % 10) as u8);
        out.push(b'0' + (value % 10) as u8);
        return;
    }
    let mut digits = [0u8; 10];
    let mut len = 0;
    loop {
        digits[len] = b'0' + (value % 10) as u8;
        len += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    while len != 0 {
        len -= 1;
        out.push(digits[len]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracking(modes: &[u16]) -> Tracking {
        let mut tracking = Tracking::default();
        for &mode in modes {
            assert!(tracking.set_mode(mode, true));
        }
        tracking
    }

    fn sgr() -> Tracking {
        tracking(&[1000, 1002, 1006])
    }

    fn bytes(tracking: Tracking, kind: MouseEvent, button: Button, col: u16, row: u16) -> Vec<u8> {
        let mut out = Vec::new();
        encode(
            tracking,
            kind,
            button,
            col,
            row,
            MouseModifiers::default(),
            &mut out,
        );
        out
    }

    /// The legacy form is not UTF-8 — a coordinate byte can be any value up to 255 — so
    /// only the SGR form may be compared as text.
    fn report(tracking: Tracking, kind: MouseEvent, button: Button, col: u16, row: u16) -> String {
        String::from_utf8(bytes(tracking, kind, button, col, row))
            .expect("this report is not text; compare it as bytes")
    }

    #[test]
    fn nothing_is_sent_when_the_child_did_not_ask() {
        let quiet = Tracking::default();
        assert!(!quiet.active());
        assert_eq!(report(quiet, MouseEvent::Press, Button::Left, 0, 0), "");
    }

    #[test]
    fn tracking_state_stays_within_two_bytes() {
        assert_eq!(std::mem::size_of::<Tracking>(), 2);
    }

    #[test]
    fn coordinates_go_out_one_based() {
        let t = sgr();
        assert_eq!(
            report(t, MouseEvent::Press, Button::Left, 0, 0),
            "\x1b[<0;1;1M"
        );
        assert_eq!(
            report(t, MouseEvent::Press, Button::Left, 41, 7),
            "\x1b[<0;42;8M"
        );
    }

    /// The one thing the original encoding cannot express, and the reason programs ask
    /// for 1006: which button was let go.
    #[test]
    fn sgr_reports_the_button_on_release_and_the_legacy_form_cannot() {
        let t = sgr();
        assert_eq!(
            report(t, MouseEvent::Release, Button::Right, 3, 4),
            "\x1b[<2;4;5m",
            "SGR keeps the button and marks the release with a lowercase final byte"
        );

        let mut legacy = sgr();
        legacy.set_mode(1006, false);
        let out = bytes(legacy, MouseEvent::Release, Button::Right, 3, 4);
        assert_eq!(out[3], 32 + 3, "the legacy release is always button 3");
    }

    #[test]
    fn a_drag_is_only_reported_when_the_child_asked_for_motion() {
        let press_only = tracking(&[1000, 1006]);
        assert_eq!(report(press_only, MouseEvent::Drag, Button::Left, 1, 1), "");

        let with_drag = sgr();
        assert_eq!(
            report(with_drag, MouseEvent::Drag, Button::Left, 1, 1),
            "\x1b[<32;2;2M",
            "bit 5 marks the report as motion"
        );
    }

    #[test]
    fn motion_with_no_button_needs_mode_1003() {
        let drag_only = sgr();
        assert_eq!(
            report(drag_only, MouseEvent::Motion, Button::Left, 1, 1),
            ""
        );

        let mut any = sgr();
        any.set_mode(1003, true);
        assert_eq!(
            report(any, MouseEvent::Motion, Button::Left, 1, 1),
            "\x1b[<35;2;2M",
            "no-button motion must not masquerade as a left-button drag"
        );
    }

    #[test]
    fn the_wheel_reports_as_its_own_button_bank() {
        let t = sgr();
        assert_eq!(
            report(t, MouseEvent::Wheel, Button::WheelUp, 0, 0),
            "\x1b[<64;1;1M"
        );
        assert_eq!(
            report(t, MouseEvent::Wheel, Button::WheelDown, 0, 0),
            "\x1b[<65;1;1M"
        );
        assert_eq!(
            report(t, MouseEvent::Wheel, Button::WheelRight, 0, 0),
            "\x1b[<66;1;1M"
        );
        assert_eq!(
            report(t, MouseEvent::Wheel, Button::WheelLeft, 0, 0),
            "\x1b[<67;1;1M"
        );
    }

    #[test]
    fn sgr_reports_back_and_forward_buttons() {
        let t = sgr();
        assert_eq!(
            report(t, MouseEvent::Press, Button::Back, 4, 5),
            "\x1b[<128;5;6M"
        );
        assert_eq!(
            report(t, MouseEvent::Release, Button::Forward, 4, 5),
            "\x1b[<129;5;6m"
        );
        let mut any = t;
        any.set_mode(1003, true);
        assert_eq!(
            report(any, MouseEvent::Motion, Button::Left, 4, 5),
            "\x1b[<35;5;6M",
            "no-button motion ignores the placeholder button"
        );
    }

    #[test]
    fn modifiers_ride_in_the_button_code() {
        let t = sgr();
        let mut out = Vec::new();
        encode(
            t,
            MouseEvent::Press,
            Button::Left,
            0,
            0,
            MouseModifiers {
                shift: true,
                control: true,
                alt: false,
            },
            &mut out,
        );
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[<20;1;1M", "4 + 16");
    }

    /// A coordinate past 223 cannot be encoded in one byte. Sending a wrapped value
    /// would put the click somewhere else entirely, so nothing is sent.
    #[test]
    fn the_legacy_encoding_refuses_a_column_it_cannot_name() {
        let legacy = tracking(&[1000]);
        let last = LEGACY_MAX - 1;
        assert_eq!(
            bytes(legacy, MouseEvent::Press, Button::Left, last, 0),
            vec![0x1b, b'[', b'M', 32, 255, 33],
            "the last column that fits, at the very top of the byte"
        );
        assert!(bytes(legacy, MouseEvent::Press, Button::Left, last + 1, 0).is_empty());
        assert!(bytes(legacy, MouseEvent::Press, Button::Left, 300, 0).is_empty());

        // SGR has no such limit — that is the point of it.
        assert_eq!(
            report(sgr(), MouseEvent::Press, Button::Left, 300, 0),
            "\x1b[<0;301;1M"
        );
    }

    #[test]
    fn legacy_reports_extended_buttons_without_wrapping_the_wire_byte() {
        let legacy = tracking(&[1000]);
        assert_eq!(
            bytes(legacy, MouseEvent::Press, Button::Back, 0, 0),
            vec![0x1b, b'[', b'M', 160, 33, 33]
        );
        assert_eq!(
            bytes(legacy, MouseEvent::Press, Button::Forward, 0, 0),
            vec![0x1b, b'[', b'M', 161, 33, 33]
        );
        assert_eq!(
            bytes(legacy, MouseEvent::Release, Button::Back, 0, 0),
            vec![0x1b, b'[', b'M', 35, 33, 33],
            "legacy releases remain button 3"
        );
    }

    /// X10 (`?9`) is the original protocol and the only one that reports a press and
    /// nothing else. A release it never asked for arrives in its input as garbage —
    /// which is why `wants` cannot keep answering `active()` for every button event.
    #[test]
    fn x10_reports_a_press_and_never_a_release() {
        let mut x10 = Tracking::default();
        assert!(x10.set_mode(9, true), "9 is a mouse mode");
        assert!(x10.active(), "a child running X10 owns the pointer");
        assert_eq!(
            bytes(x10, MouseEvent::Press, Button::Left, 0, 0),
            vec![0x1b, b'[', b'M', 32, 33, 33]
        );
        assert!(bytes(x10, MouseEvent::Release, Button::Left, 0, 0).is_empty());
        assert!(bytes(x10, MouseEvent::Drag, Button::Left, 0, 0).is_empty());
        assert!(bytes(x10, MouseEvent::Motion, Button::Left, 0, 0).is_empty());
        assert!(bytes(x10, MouseEvent::Wheel, Button::WheelUp, 0, 0).is_empty());
        assert!(bytes(x10, MouseEvent::Press, Button::Back, 0, 0).is_empty());
    }

    /// X10's button byte has no modifier bits. Sending them anyway would have the child
    /// decode a shift-click as button 3 — a different button, not a modified one.
    #[test]
    fn x10_does_not_encode_modifiers() {
        let mut x10 = Tracking::default();
        x10.set_mode(9, true);
        let mut plain = Vec::new();
        encode(
            x10,
            MouseEvent::Press,
            Button::Left,
            2,
            3,
            MouseModifiers::default(),
            &mut plain,
        );
        let mut shifted = Vec::new();
        encode(
            x10,
            MouseEvent::Press,
            Button::Left,
            2,
            3,
            MouseModifiers {
                shift: true,
                control: true,
                alt: true,
            },
            &mut shifted,
        );
        assert_eq!(plain, shifted, "X10 has nowhere to put a modifier");
    }

    /// 1000 after 9 selects the normal event level while both reported bits remain set.
    #[test]
    fn adding_1000_to_x10_brings_the_release_and_its_modifiers_back() {
        let mut both = Tracking::default();
        both.set_mode(9, true);
        both.set_mode(1000, true);
        assert!(both.wants(MouseEvent::Release));
        let mut out = Vec::new();
        encode(
            both,
            MouseEvent::Press,
            Button::Left,
            0,
            0,
            MouseModifiers {
                shift: true,
                ..Default::default()
            },
            &mut out,
        );
        assert_eq!(out[3], 32 + 4, "the shift bit is back");
    }

    #[test]
    fn reported_bits_are_independent_while_the_active_selector_is_exclusive() {
        let mut t = Tracking::default();
        assert!(t.set_mode(1000, true));
        assert_eq!(t.mode(1000), Some(true));
        assert_eq!(t.mode(1002), Some(false));
        assert_eq!(t.mode(1006), Some(false));
        assert!(t.set_mode(1006, true));
        assert_eq!(t.mode(1006), Some(true));
        assert!(t.set_mode(1002, true));
        assert_eq!(t.mode(1002), Some(true));
        assert!(t.wants(MouseEvent::Drag));
        assert!(t.set_mode(1000, false));
        assert_eq!(t.mode(1000), Some(false));
        assert_eq!(t.mode(1002), Some(true), "1002's reported bit remains set");
        assert!(
            !t.active(),
            "resetting even an inactive tracking mode selects no events"
        );
        assert!(!t.set_mode(2004, true), "not a mouse mode");
    }

    #[test]
    fn sgr_pixel_mode_uses_the_reserved_selector_and_keeps_reported_bits_independent() {
        let mut t = tracking(&[1003, 1006]);
        assert!(t.set_mode(1016, true));
        assert_eq!(t.mode(1006), Some(true));
        assert_eq!(t.mode(1016), Some(true));
        assert!(t.sgr_pixels(), "the last set format is active");

        assert!(t.set_mode(1016, false));
        assert_eq!(t.mode(1006), Some(true), "1006's reported bit remains set");
        assert_eq!(t.mode(1016), Some(false));
        assert!(
            !t.sgr_pixels(),
            "reset selects legacy rather than falling back to 1006"
        );
    }

    #[test]
    fn sgr_pixels_are_zero_based_decimal_coordinates_without_truncation() {
        let mut t = tracking(&[1003, 1016]);
        let mut out = Vec::with_capacity(32);
        assert!(encode_pixels(
            t,
            MouseEvent::Press,
            Button::Left,
            0,
            0,
            MouseModifiers::default(),
            &mut out,
        ));
        assert_eq!(out, b"\x1b[<0;0;0M");

        out.clear();
        assert!(encode_pixels(
            t,
            MouseEvent::Wheel,
            Button::WheelDown,
            u32::MAX,
            600_001,
            MouseModifiers {
                shift: true,
                alt: true,
                control: true,
            },
            &mut out,
        ));
        assert_eq!(out, b"\x1b[<93;4294967295;600001M");

        out.clear();
        assert!(t.set_mode(1006, true));
        assert!(
            !encode_pixels(
                t,
                MouseEvent::Press,
                Button::Left,
                21,
                42,
                MouseModifiers::default(),
                &mut out,
            ),
            "a pixel-only caller must not alias the active 1006 format"
        );
        assert!(out.is_empty());
    }

    #[test]
    fn sgr_signed_pixels_preserve_negative_and_i32_boundary_values() {
        let t = tracking(&[1003, 1016]);
        let mut out = Vec::with_capacity(64);
        assert!(encode_pixels_signed(
            t,
            MouseEvent::Release,
            Button::Back,
            i32::MIN,
            -1,
            MouseModifiers::default(),
            &mut out,
        ));
        assert_eq!(out, b"\x1b[<128;-2147483648;-1m");

        out.clear();
        assert!(encode_pixels_signed(
            t,
            MouseEvent::Wheel,
            Button::WheelRight,
            i32::MAX,
            0,
            MouseModifiers::default(),
            &mut out,
        ));
        assert_eq!(out, b"\x1b[<66;2147483647;0M");
    }

    #[test]
    fn cell_only_encoder_fails_closed_while_sgr_pixels_are_active() {
        let t = tracking(&[1000, 1016]);
        assert!(bytes(t, MouseEvent::Press, Button::Left, 2, 4).is_empty());
    }
}
