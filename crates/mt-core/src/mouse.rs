//! Mouse reporting: what the terminal sends the child when a program asks to see the
//! pointer.
//!
//! Four private modes matter, and they are independent of each other:
//!
//! * **9** — X10, the original protocol: a press, and nothing else. No release, no
//!   motion, no modifier bits. Still asked for by `mc` and other programs written
//!   against the 1980s protocol, and it is the one mode that makes `wants` more than a
//!   restatement of `active`.
//! * **1000** — report presses and releases.
//! * **1002** — the above plus motion, but only while a button is held. This is what
//!   `vim`'s visual drag and `tmux`'s pane resize use.
//! * **1006** — SGR encoding. Without it a coordinate is a byte with an offset of 32,
//!   which cannot express a column past 223; with it the report is decimal text and
//!   the limit is gone. Every program that asks for 1002 asks for 1006 too.
//!
//! Reporting suppresses the terminal's own selection and scrollback gestures, which is
//! why `Tracking::wants` is asked before anything else is done with a pointer event.

/// Which pointer events the child has asked to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tracking {
    /// DECSET 9: X10, presses only. See [`Self::x10_only`] for what it suppresses.
    pub x10: bool,
    /// DECSET 1000: presses and releases.
    pub buttons: bool,
    /// DECSET 1002: motion while a button is down.
    pub drag: bool,
    /// DECSET 1003: motion always, button or not.
    pub any_motion: bool,
    /// DECSET 1006: SGR encoding rather than the 1-byte-per-coordinate original.
    pub sgr: bool,
}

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
        self.x10 || self.buttons || self.drag || self.any_motion
    }

    /// Whether this particular event is wanted.
    pub const fn wants(self, kind: MouseEvent) -> bool {
        match kind {
            // A wheel notch is a press, and X10 reports presses. Judgment, not
            // spec — X10 predates the wheel entirely — but the alternative leaves a
            // program that asked for mode 9 with a dead wheel, and `?1007`'s
            // alternate-scroll path already yields to whatever `wants(Wheel)` says.
            MouseEvent::Press | MouseEvent::Wheel => self.active(),
            // The one event X10 does not have. `active()` would answer true here and
            // send a report the child never asked for, which lands in its input as
            // garbage rather than as a release it can ignore.
            MouseEvent::Release => self.buttons || self.drag || self.any_motion,
            MouseEvent::Drag => self.drag || self.any_motion,
            MouseEvent::Motion => self.any_motion,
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
        self.x10 && !self.buttons && !self.drag && !self.any_motion
    }

    /// Applies a DECSET/DECRST. Returns false for a code this does not own.
    pub fn set_mode(&mut self, code: u16, on: bool) -> bool {
        match code {
            9 => self.x10 = on,
            1000 => self.buttons = on,
            1002 => self.drag = on,
            1003 => self.any_motion = on,
            1006 => self.sgr = on,
            _ => return false,
        }
        true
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
pub enum Button {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

impl Button {
    /// The button's bits in the report's button byte.
    const fn code(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
            // Wheel buttons live in a separate bank, bit 6 set.
            Self::WheelUp => 64,
            Self::WheelDown => 65,
        }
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

    // X10 alone has no modifier bits to set — see `Tracking::x10_only`.
    let modifiers = if tracking.x10_only() {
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

    if tracking.sgr {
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

fn push_decimal(out: &mut Vec<u8>, mut value: u32) {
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
    out.extend(digits[..len].iter().rev());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sgr() -> Tracking {
        Tracking {
            buttons: true,
            drag: true,
            sgr: true,
            ..Default::default()
        }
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

        let legacy = Tracking {
            sgr: false,
            ..sgr()
        };
        let out = bytes(legacy, MouseEvent::Release, Button::Right, 3, 4);
        assert_eq!(out[3], 32 + 3, "the legacy release is always button 3");
    }

    #[test]
    fn a_drag_is_only_reported_when_the_child_asked_for_motion() {
        let press_only = Tracking {
            buttons: true,
            sgr: true,
            ..Default::default()
        };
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
        any.any_motion = true;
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
        let legacy = Tracking {
            buttons: true,
            sgr: false,
            ..Default::default()
        };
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

    /// 1000 on top of 9 is a superset, not a conflict: the child asked for releases, so
    /// it gets them, modifiers and all.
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
    fn the_modes_are_independent_of_each_other() {
        let mut t = Tracking::default();
        assert!(t.set_mode(1000, true));
        assert!(t.buttons && !t.drag && !t.sgr);
        assert!(t.set_mode(1006, true));
        assert!(t.sgr);
        assert!(t.set_mode(1002, true));
        assert!(t.drag);
        assert!(t.set_mode(1000, false));
        assert!(!t.buttons);
        assert!(t.drag, "1002 is not switched off by 1000");
        assert!(!t.set_mode(2004, true), "not a mouse mode");
    }
}
