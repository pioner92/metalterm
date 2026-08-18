//! One settings row: a label, its sub-label, and whichever control §4 gives the field.
//!
//! One view class rather than one per control. The five controls differ by about twenty
//! lines of drawing each and share every other thing a row does — measuring its own
//! height, placing its label gutter, reporting a change — so five classes would be four
//! copies of the same view.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSEvent, NSEventModifierFlags, NSGraphicsContext, NSPasteboard,
    NSPasteboardTypeString, NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSTimer};

use mt_core::settings::{
    Control, Field, Value, choices, control_of, format_value, max_value, range,
};

use super::edit::Line;
use super::screen::Stub;

use super::palette::{Palette, fonts};
use super::{
    CARET_W, CHIP_GAP, CHIP_H, CHIP_PAD_X, CHIP_RADIUS, LABEL_GAP, LABEL_STACK_GAP, SLIDER_KNOB,
    SLIDER_TRACK, SLIDER_VALUE_GAP, SLIDER_W, STEPPER_BUTTON, STEPPER_GAP, STEPPER_VALUE_W, TEXT_H,
    TEXT_PAD_X, TEXT_RADIUS, TEXT_W, TOGGLE_H, TOGGLE_INSET, TOGGLE_KNOB, TOGGLE_RADIUS, TOGGLE_W,
    draw_text, read, sc, text_width, write,
};
use crate::view::guard;

/// What a press carries that a text box needs and no other control does (`R9h-05`).
///
/// A struct rather than two `bool` arguments so a call site cannot swap them: `hit` already
/// takes one `bool`, and a third and fourth beside it would be exactly the shape of that
/// bug. `hit` has one caller — `mouseDown:` — which is why there is no "plain click"
/// constant here: an unused one would be a second way to say something only one site says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextPress {
    /// Shift was down: extend the selection from the caret rather than replacing it.
    pub shift: bool,
    /// The second click of a double: take the word under the pointer.
    pub double: bool,
}

/// What a row is: a real setting, or something the design draws that this build does not
/// implement yet.
pub enum Kind {
    Wired(Field),
    Stub {
        label: &'static str,
        sublabel: &'static str,
        stub: Stub,
    },
}

pub struct RowIvars {
    kind: Kind,
    /// Whether the label column is the fixed gutter §2 gives Motion, or the label and its
    /// control at opposite ends of the cell.
    gutter: Cell<bool>,
    palette: RefCell<Palette>,
    /// Chip rects from the last draw, in this view's coordinates — a click reads them
    /// rather than re-deriving a layout that depended on measured text.
    hits: RefCell<Vec<(NSRect, Value)>>,
    /// The slider's track from the last draw, for the same reason.
    track: Cell<Option<NSRect>>,
    /// The stepper's two buttons: minus, then plus.
    steps: RefCell<Vec<(NSRect, f64)>>,
    /// Where the toggle's knob is, 0 off … 1 on, and where it is heading.
    ///
    /// The design animates it — `transition:left .18s ease, background .18s ease` — and a
    /// switch that teleports is the one control where the jump is the whole gesture.
    knob: Cell<f64>,
    knob_target: Cell<f64>,
    knob_timer: RefCell<Option<Retained<NSTimer>>>,
    /// `Control::Text` only: the draft being typed, with its caret.
    ///
    /// The draft is separate from the stored value on purpose. §1.1 says there is no Save
    /// button and every other control writes on the gesture — but a text field has no
    /// gesture until the user stops, and writing on each keystroke would put a half-typed
    /// `/bin/z` in the file. Enter and losing focus commit; Escape throws the draft away.
    ///
    /// The editing itself lives in [`edit::Line`], which has no AppKit in it and therefore
    /// has tests.
    editing: Cell<bool>,
    draft: RefCell<Line>,
    /// How far the draft is scrolled left inside its box, so a path longer than the
    /// control stays editable at its end.
    text_scroll: Cell<f64>,
    /// The text box from the last draw, for the same reason the slider keeps its track.
    text_box: Cell<Option<NSRect>>,
    /// Whether the press that is still down landed in the text box (`R9h-05`).
    ///
    /// A drag has to know which control it started on: `mouseDragged:` already belongs to
    /// the slider, and a drag that began on the value box must not move a slider on the
    /// same row — nor may a drag that began on the track start selecting text.
    text_dragging: Cell<bool>,
}

define_class!(
    // SAFETY: NSView imposes no subclassing requirements we violate; no Drop impl.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MTSettingsRow"]
    #[ivars = RowIvars]
    pub struct RowView;

    impl RowView {
        /// Origin at the top-left, like every view in this screen — the document builds
        /// downward and mixing conventions is how a row ends up drawn upside down.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            guard("row drawRect:", || self.draw());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            guard("row mouseDown:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                // `R9h-05`: the two facts a text press needs and a click on anything else
                // has no use for — shift extends the selection, and the second click of a
                // double takes the word. Read here because `mouseDown:` is the only place
                // in this file that has an `NSEvent` to read them from.
                let shift = event
                    .modifierFlags()
                    .contains(NSEventModifierFlags::Shift);
                let double = event.clickCount() >= 2;
                self.hit(point, true, TextPress { shift, double });
            });
        }

        /// One frame of the toggle's 180 ms travel.
        #[unsafe(method(tickKnob))]
        fn tick_knob(&self) {
            guard("tickKnob", || self.advance_knob());
        }

        /// A slider follows the pointer, and so does a selection in a text box. The chips
        /// and the toggle do not — a drag across them would set every value it passed over.
        ///
        /// **Which one this is was decided at `mouseDown:`**, not here (`R9h-05`): a drag
        /// that began in the value box keeps selecting even once the pointer has left the
        /// box — dragging off the end of a field to select to it is the ordinary gesture —
        /// and it must never reach the slider on the same row.
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            guard("row mouseDragged:", || {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                if self.ivars().text_dragging.get() {
                    self.drag_text(point.x);
                    return;
                }
                self.drag_slider(point);
            });
        }

        /// The press is over: the next drag is somebody else's.
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            guard("row mouseUp:", || self.ivars().text_dragging.set(false));
        }

        /// Only a text row takes the keyboard. Every other control is a click, and a row
        /// that could be tabbed to but does nothing with a key is a focus ring that lies.
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            guard("row acceptsFirstResponder", || self.is_text())
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            guard("row becomeFirstResponder", || {
                if !self.is_text() {
                    return false;
                }
                self.begin_editing();
                true
            })
        }

        /// Losing focus commits, the way clicking away from any other control here leaves
        /// its value where the gesture put it. Escape is the only way to discard a draft,
        /// and it is handled in `keyDown:` before this runs.
        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            guard("row resignFirstResponder", || {
                self.commit_draft();
                self.ivars().editing.set(false);
                self.setNeedsDisplay(true);
                true
            })
        }

        /// ⌘V, and it has to be an action rather than a key.
        ///
        /// `menu.rs:273-275` puts a **Paste** item on the main menu with key `v` and
        /// selector `paste:`. AppKit offers a key equivalent to the menu through
        /// `performKeyEquivalent:` **before** anything reaches `keyDown:`, so the menu wins
        /// and sends `paste:` down the responder chain. Without this method the chain would
        /// walk past a focused field — the `'v'` arm in `edit_key` below can never see ⌘V
        /// while that menu item exists, and is kept only for a build that drops it.
        #[unsafe(method(paste:))]
        fn menu_paste(&self, _sender: Option<&objc2::runtime::AnyObject>) {
            guard("row paste:", || {
                if self.is_text() && self.ivars().editing.get() {
                    self.paste_into_draft();
                }
            });
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // Not swallowed when this row does not want it: `⌘⇧R` resets the visible tab
            // and Escape closes the window, and both live on `RootView` up the responder
            // chain. A text row that ate every key would take them away from the window
            // for as long as a field had focus.
            let handled = guard("row keyDown:", || self.edit_key(event));
            if !handled {
                let _: () = unsafe { msg_send![super(self), keyDown: event] };
            }
        }
    }
);

impl RowView {
    pub(crate) fn new(mtm: MainThreadMarker, kind: Kind, gutter: bool) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RowIvars {
            kind,
            gutter: Cell::new(gutter),
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
            hits: RefCell::new(Vec::new()),
            track: Cell::new(None),
            steps: RefCell::new(Vec::new()),
            knob: Cell::new(-1.0),
            knob_target: Cell::new(0.0),
            knob_timer: RefCell::new(None),
            editing: Cell::new(false),
            draft: RefCell::new(Line::new(String::new())),
            text_scroll: Cell::new(0.0),
            text_box: Cell::new(None),
            text_dragging: Cell::new(false),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this
    }

    /// The setting behind this row, if there is one.
    pub(crate) fn field(&self) -> Option<Field> {
        match self.ivars().kind {
            Kind::Wired(field) => Some(field),
            Kind::Stub { .. } => None,
        }
    }

    /// A stub is drawn but never written to, so it takes no clicks either.
    fn wired(&self) -> Option<Field> {
        self.field()
    }

    /// Rebuilds the palette. Called after a theme change, which moves every colour at once.
    pub(crate) fn retheme(&self) {
        *self.ivars().palette.borrow_mut() = Palette::for_theme(&super::current_theme());
        self.setNeedsDisplay(true);
    }

    /// Where the control starts, and how wide it may be.
    /// Where the control starts, and how wide it may be.
    ///
    /// Always the design's fixed gutter — `width:216px;flex:none` then `gap:16px`. The
    /// flush-right variant was this implementation's, and it put every control at a
    /// different x down the column.
    fn control_box(&self, width: f64) -> (f64, f64) {
        let x = sc(super::LABEL_COL_W) + sc(LABEL_GAP);
        let room = (width - x).max(0.0);
        // Chips take the rest so they can wrap; everything else keeps the design's own
        // width, because a slider given the whole window is what §4 never draws.
        let needed = if self
            .wired()
            .is_some_and(|f| control_of(f) == Control::Chips)
        {
            room
        } else {
            self.control_width(width).min(room)
        };
        (x, needed)
    }

    /// How wide this row's control wants to be.
    fn control_width(&self, width: f64) -> f64 {
        let Some(field) = self.wired() else {
            // A stub's control is drawn at a fixed size, so it reserves one.
            return sc(super::STUB_W);
        };
        let palette = self.ivars().palette.borrow();
        match control_of(field) {
            Control::Toggle => sc(TOGGLE_W),
            Control::Slider => sc(SLIDER_W),
            Control::Stepper => {
                let value = format_value(field, &read(field));
                let font = fonts::body(fonts::VALUE_PT);
                let _ = value;
                2.0 * sc(STEPPER_BUTTON) + 2.0 * sc(STEPPER_GAP) + sc(STEPPER_VALUE_W)
            }
            Control::Chips => {
                let font = fonts::body(fonts::VALUE_PT);
                let total: f64 = choices(field)
                    .iter()
                    .map(|(label, _)| {
                        text_width(label, &font, &palette.fg) + 2.0 * sc(CHIP_PAD_X) + sc(CHIP_GAP)
                    })
                    .sum();
                (total - sc(CHIP_GAP)).max(0.0).min(width)
            }
            Control::Text => sc(TEXT_W),
            Control::Cards => 0.0,
        }
    }

    /// This row's height at a given width — chips wrap, so it is not a constant.
    pub(crate) fn height_for(&self, width: f64) -> f64 {
        // `min-height:30px` plus the two stacked label lines, whichever is taller.
        let base = sc(super::ROW_H)
            .max(sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP) + sc(fonts::SUBLABEL_PT) + sc(8.0));
        let Some(field) = self.wired() else {
            return base;
        };
        if control_of(field) != Control::Chips {
            return base;
        }
        let (_, avail) = self.control_box(width);
        let lines = self.chip_lines(avail.max(1.0)).len() as f64;
        base + (lines - 1.0).max(0.0) * (sc(CHIP_H) + sc(CHIP_GAP))
    }

    /// How many chips fit on each line. Never an empty line: a chip wider than the run
    /// gets a line to itself rather than being dropped.
    fn chip_lines(&self, width: f64) -> Vec<usize> {
        let Some(field) = self.wired() else {
            return Vec::new();
        };
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);
        let widths: Vec<f64> = choices(field)
            .iter()
            .map(|(label, _)| text_width(label, &font, &palette.fg) + 2.0 * sc(CHIP_PAD_X))
            .collect();
        let mut lines = Vec::new();
        let mut count = 0usize;
        let mut used = 0.0;
        for w in widths {
            let needed = if count == 0 {
                w
            } else {
                used + sc(CHIP_GAP) + w
            };
            if count > 0 && needed > width {
                lines.push(count);
                count = 1;
                used = w;
            } else {
                count += 1;
                used = needed;
            }
        }
        if count > 0 {
            lines.push(count);
        }
        lines
    }

    fn draw(&self) {
        let bounds = self.bounds();
        let Kind::Wired(field) = self.ivars().kind else {
            self.draw_stub();
            return;
        };
        let palette = self.ivars().palette.borrow();

        // §2's label column: the name, and under it the sub-label that says what it does.
        // `400 11.5px` on `#e2d8c9` — the theme's own foreground, not a medium cut.
        let label_font = fonts::body(fonts::LABEL_PT);
        let sub_font = fonts::body(fonts::SUBLABEL_PT);
        let strong = palette.fg.clone();
        // `#5f5c56` is `THEMES.md` §2's metadata tier.
        let faint = palette.tier(0.38);
        let (control_x, _) = self.control_box(bounds.size.width);
        let top = (self.bounds().size.height
            - (sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP) + sc(fonts::SUBLABEL_PT)))
        .max(0.0)
            / 2.0;
        // Cropped to the label column: a sub-label is a sentence and would otherwise run
        // out under the control it describes.
        let column = (control_x - sc(LABEL_GAP)).max(0.0);
        super::draw_text_clipped(
            field.label(),
            NSRect::new(
                NSPoint::new(0.0, top),
                NSSize::new(column, sc(fonts::LABEL_PT) + 4.0),
            ),
            &label_font,
            &strong,
        );
        super::draw_text_clipped(
            super::note(field),
            NSRect::new(
                NSPoint::new(0.0, top + sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP)),
                NSSize::new(column, sc(fonts::SUBLABEL_PT) + 4.0),
            ),
            &sub_font,
            &faint,
        );

        // §6's dim tag, at the label gutter's right edge so it lines up down the column:
        // `new tabs` on a row the tab in front of you will not show, `resizes the grid` on
        // the two that move the cell. `Apply` promised this tag and nothing drew it —
        // three `Respawn` rows shipped on 2026-08-18 and each silently did nothing to the
        // open tab (`R9e-01`). Every hint fits beside its label, which
        // `an_apply_hint_fits_beside_its_label` measures rather than assumes.
        if let Some(hint) = field.apply_hint() {
            let hint_x = column - text_width(hint, &sub_font, &faint);
            if hint_x > text_width(field.label(), &label_font, &strong) + sc(LABEL_GAP) {
                super::draw_text_clipped(
                    hint,
                    NSRect::new(
                        // Half the difference in point size, so the smaller tag sits on
                        // the label's optical line rather than riding above it.
                        NSPoint::new(hint_x, top + sc(fonts::LABEL_PT - fonts::SUBLABEL_PT) / 2.0),
                        NSSize::new(column - hint_x, sc(fonts::SUBLABEL_PT) + 4.0),
                    ),
                    &sub_font,
                    &faint,
                );
            }
        }

        let (x, avail) = (control_x, self.control_box(bounds.size.width).1);
        let centre = bounds.size.height / 2.0;
        drop(palette);
        match control_of(field) {
            Control::Toggle => self.draw_toggle(x, centre),
            Control::Chips => self.draw_chips(x, avail),
            Control::Slider => self.draw_slider(x, centre, avail),
            Control::Stepper => self.draw_stepper(x, centre, avail),
            Control::Text => self.draw_text_field(x, centre, avail),
            Control::Cards => {}
        }
    }

    /// A row the design draws and this build does not implement.
    ///
    /// Dimmed, and its sub-label replaced with `not wired yet`. `SETTINGS.md` §1.3 wants
    /// the row absent instead; drawing it was asked for, so the compromise is that it
    /// never pretends to work — it takes no clicks and writes nothing.
    fn draw_stub(&self) {
        let Kind::Stub {
            label,
            sublabel,
            stub,
        } = self.ivars().kind
        else {
            return;
        };
        let bounds = self.bounds();
        let palette = self.ivars().palette.borrow();
        let label_font = fonts::medium(fonts::LABEL_PT);
        let sub_font = fonts::body(fonts::SUBLABEL_PT);
        // The whole row reads as unavailable — title, note and control together. The
        // signal used to live on the sidebar instead, which said the *section* was missing
        // when what is missing is the switching: `Keys` has a keymap, it just cannot be
        // changed. Saying it on the control, and on the title above it, is the one place
        // it is true.
        //
        // A binding is the exception, and drawn live. `⌘K` really does open the palette —
        // the shortcut works, only re-recording it does not — so dimming the row said the
        // wrong thing about eight keys that all fire.
        let keycap = matches!(stub, Stub::Keycap(_));
        let ink = if keycap {
            palette.fg.clone()
        } else {
            palette.tier(0.42)
        };
        let faint = palette.tier(if keycap { 0.38 } else { 0.24 });
        // A control nothing can move: a shade under the note, so it never reads as live.
        let off = palette.tier(0.24);
        let off_bg = palette.tier(0.03);

        let (x, width) = self.control_box(bounds.size.width);
        let column = (x - sc(LABEL_GAP)).max(0.0);
        let top = (bounds.size.height
            - (sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP) + sc(fonts::SUBLABEL_PT)))
        .max(0.0)
            / 2.0;
        super::draw_text_clipped(
            label,
            NSRect::new(
                NSPoint::new(0.0, top),
                NSSize::new(column, sc(fonts::LABEL_PT) + 4.0),
            ),
            &label_font,
            &ink,
        );
        // No note under a binding: the design gives it none, and marking eight of them
        // said the same thing eight times over a tab that is unwired end to end.
        let under = if keycap {
            String::new()
        } else if sublabel.is_empty() {
            "not wired yet".to_string()
        } else {
            format!("{sublabel} \u{00b7} not wired yet")
        };
        super::draw_text_clipped(
            &under,
            NSRect::new(
                NSPoint::new(0.0, top + sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP)),
                NSSize::new(column, sc(fonts::SUBLABEL_PT) + 4.0),
            ),
            &sub_font,
            &faint,
        );

        let centre = bounds.size.height / 2.0;
        let font = fonts::body(fonts::VALUE_PT);
        // The fill is already set by the caller; `pill` sets its own inert one first.
        let cap = |rect: NSRect, radius: f64| {
            unsafe {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, radius, radius)
            }
            .fill();
        };
        let pill = |rect: NSRect, radius: f64| {
            off_bg.setFill();
            cap(rect, radius);
        };
        match stub {
            Stub::Chips(options, selected) => {
                let mut cx = x;
                for (index, label) in options.iter().enumerate() {
                    let w = text_width(label, &font, &palette.fg) + 2.0 * sc(CHIP_PAD_X);
                    let rect = NSRect::new(
                        NSPoint::new(cx, (sc(super::ROW_H) - sc(CHIP_H)) / 2.0),
                        NSSize::new(w, sc(CHIP_H)),
                    );
                    if index == selected {
                        // Still the accent, at the strength the rest of the row is drawn
                        // at: which one is chosen is real, and only the choosing is not.
                        Palette::wash(&palette.accent, 0.10).setFill();
                        unsafe {
                            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                                rect,
                                sc(CHIP_RADIUS),
                                sc(CHIP_RADIUS),
                            )
                        }
                        .fill();
                    } else {
                        pill(rect, sc(CHIP_RADIUS));
                    }
                    let ink = if index == selected {
                        Palette::wash(&palette.accent, 0.45)
                    } else {
                        off.clone()
                    };
                    draw_text(
                        label,
                        NSPoint::new(
                            cx + sc(CHIP_PAD_X),
                            rect.origin.y + (sc(CHIP_H) - fonts::VALUE_PT) / 2.0 - 2.0,
                        ),
                        &font,
                        &ink,
                    );
                    cx += w + sc(CHIP_GAP);
                }
            }
            Stub::Toggle(on) => {
                let rect = NSRect::new(
                    NSPoint::new(x, centre - sc(TOGGLE_H) / 2.0),
                    NSSize::new(sc(TOGGLE_W), sc(TOGGLE_H)),
                );
                if on {
                    Palette::wash(&palette.accent, 0.10).setFill();
                } else {
                    off_bg.setFill();
                }
                unsafe {
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        rect,
                        sc(TOGGLE_H) / 2.0,
                        sc(TOGGLE_H) / 2.0,
                    )
                }
                .fill();
                let inset = 2.0;
                let d = sc(TOGGLE_H) - 2.0 * inset;
                let knob_x = if on { sc(TOGGLE_W) - d - inset } else { inset };
                // The knob carries no accent even when the switch reads on: a switch that
                // cannot be thrown should not look like the live one two rows above it.
                off.setFill();
                unsafe {
                    NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                        NSPoint::new(rect.origin.x + knob_x, rect.origin.y + inset),
                        NSSize::new(d, d),
                    ))
                }
                .fill();
            }
            Stub::Slider(value) => {
                let w = text_width(value, &font, &palette.fg);
                let track_w = (width - w - sc(SLIDER_VALUE_GAP)).max(sc(SLIDER_TRACK));
                pill(
                    NSRect::new(
                        NSPoint::new(x, centre - sc(SLIDER_TRACK) / 2.0),
                        NSSize::new(track_w, sc(SLIDER_TRACK)),
                    ),
                    sc(SLIDER_TRACK) / 2.0,
                );
                draw_text(
                    value,
                    NSPoint::new(x + width - w, centre - fonts::VALUE_PT / 2.0 - 2.0),
                    &font,
                    &off,
                );
            }
            Stub::Keycap(keys) => {
                let cap_font = fonts::medium(fonts::VALUE_PT);
                let w = text_width(keys, &cap_font, &palette.fg) + 2.0 * sc(CHIP_PAD_X);
                let rect = NSRect::new(
                    NSPoint::new(x + width - w, centre - sc(CHIP_H) / 2.0),
                    NSSize::new(w, sc(CHIP_H)),
                );
                // The design's own `rgba(255,255,255,.05)` under `#c8bdae` — a live chip,
                // because the shortcut it prints is live.
                palette.tier(0.05).setFill();
                cap(rect, 6.0);
                draw_text(
                    keys,
                    NSPoint::new(
                        rect.origin.x + sc(CHIP_PAD_X),
                        centre - sc(fonts::VALUE_PT) / 2.0 - 2.0,
                    ),
                    &cap_font,
                    &palette.fg,
                );
            }
            Stub::Info(value) => {
                let w = text_width(value, &font, &palette.fg);
                draw_text(
                    value,
                    NSPoint::new(x + width - w, centre - fonts::VALUE_PT / 2.0 - 2.0),
                    &font,
                    &off,
                );
            }
        }
    }

    fn draw_toggle(&self, x: f64, centre: f64) {
        let Some(field) = self.wired() else { return };
        let on = read(field).as_bool().unwrap_or(false);
        let palette = self.ivars().palette.borrow();
        self.aim_knob(on);
        let t = self.ivars().knob.get().clamp(0.0, 1.0);
        let track = NSRect::new(
            NSPoint::new(x, centre - sc(TOGGLE_H) / 2.0),
            NSSize::new(sc(TOGGLE_W), sc(TOGGLE_H)),
        );
        // `rgba(255,180,110,.3)` over `rgba(255,255,255,.09)`, with a half-point border a
        // shade stronger than each. Both cross-fade with the knob's travel.
        Palette::mix(
            &palette.tier(0.09),
            &Palette::wash(&palette.accent, 0.30),
            t,
        )
        .setFill();
        let path = unsafe {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                track,
                sc(TOGGLE_RADIUS),
                sc(TOGGLE_RADIUS),
            )
        };
        path.fill();
        Palette::mix(
            &palette.tier(0.12),
            &Palette::wash(&palette.accent, 0.40),
            t,
        )
        .setStroke();
        path.setLineWidth(0.5);
        path.stroke();

        let d = sc(TOGGLE_KNOB);
        let inset = sc(TOGGLE_INSET);
        let knob_x = inset + t * (sc(TOGGLE_W) - d - 2.0 * inset);
        // `#75726b` off, the accent on — a knob that stays one colour reads as a pill.
        Palette::mix(&palette.tier(0.44), &palette.accent, t).setFill();
        unsafe {
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                NSPoint::new(track.origin.x + knob_x, track.origin.y + inset),
                NSSize::new(d, d),
            ))
        }
        .fill();
        drop(palette);
        self.ivars().hits.replace(vec![(track, Value::Bool(!on))]);
    }

    fn draw_chips(&self, x: f64, width: f64) {
        let Some(field) = self.wired() else { return };
        let current = read(field);
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);
        let lines = self.chip_lines(width.max(1.0));
        let all = choices(field);
        let mut hits = Vec::with_capacity(all.len());

        let mut index = 0usize;
        let mut y = (sc(super::ROW_H) - sc(CHIP_H)) / 2.0;
        for count in lines {
            let mut cx = x;
            for _ in 0..count {
                let Some((label, value)) = all.get(index) else {
                    break;
                };
                index += 1;
                let w = text_width(label, &font, &palette.fg) + 2.0 * sc(CHIP_PAD_X);
                let rect = NSRect::new(NSPoint::new(cx, y), NSSize::new(w, sc(CHIP_H)));
                let selected = *value == current;
                if selected {
                    Palette::wash(&palette.accent, 0.22).setFill();
                } else {
                    palette.tier(0.06).setFill();
                }
                unsafe {
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        rect,
                        sc(CHIP_RADIUS),
                        sc(CHIP_RADIUS),
                    )
                }
                .fill();
                let ink = if selected {
                    palette.accent.clone()
                } else {
                    palette.tier(0.62)
                };
                let text_y = y + (sc(CHIP_H) - fonts::VALUE_PT) / 2.0 - 2.0;
                draw_text(
                    label,
                    NSPoint::new(cx + sc(CHIP_PAD_X), text_y),
                    &font,
                    &ink,
                );
                hits.push((rect, value.clone()));
                cx += w + sc(CHIP_GAP);
            }
            y += sc(CHIP_H) + sc(CHIP_GAP);
        }
        drop(palette);
        self.ivars().hits.replace(hits);
    }

    fn draw_slider(&self, x: f64, centre: f64, width: f64) {
        let Some(field) = self.wired() else { return };
        let value = read(field);
        let (min, max, _) = range(field);
        let now = value.as_float().unwrap_or(min);
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);

        // Reserved against the row's widest value, not its current one, so the track keeps
        // its length while the number under the knob gains a digit.
        let widest = format_value(field, &max_value(field));
        let reserve = text_width(&widest, &font, &palette.fg);
        let track_w = (width - reserve - sc(SLIDER_VALUE_GAP)).max(sc(SLIDER_TRACK));
        let track = NSRect::new(
            NSPoint::new(x, centre - sc(SLIDER_TRACK) / 2.0),
            NSSize::new(track_w, sc(SLIDER_TRACK)),
        );
        palette.tier(0.12).setFill();
        unsafe {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                track,
                sc(SLIDER_TRACK) / 2.0,
                sc(SLIDER_TRACK) / 2.0,
            )
        }
        .fill();

        let t = ((now - min) / (max - min)).clamp(0.0, 1.0);
        palette.accent.setFill();
        unsafe {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                NSRect::new(
                    track.origin,
                    NSSize::new((track_w * t).max(sc(SLIDER_TRACK)), sc(SLIDER_TRACK)),
                ),
                sc(SLIDER_TRACK) / 2.0,
                sc(SLIDER_TRACK) / 2.0,
            )
        }
        .fill();

        palette.fg.setFill();
        unsafe {
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                NSPoint::new(
                    x + track_w * t - sc(SLIDER_KNOB) / 2.0,
                    centre - sc(SLIDER_KNOB) / 2.0,
                ),
                NSSize::new(sc(SLIDER_KNOB), sc(SLIDER_KNOB)),
            ))
        }
        .fill();

        let text = format_value(field, &value);
        let w = text_width(&text, &font, &palette.fg);
        draw_text(
            &text,
            NSPoint::new(x + width - w, centre - fonts::VALUE_PT / 2.0 - 2.0),
            &font,
            &palette.tier(0.92),
        );
        drop(palette);
        self.ivars().track.set(Some(track));
    }

    fn draw_stepper(&self, x: f64, centre: f64, width: f64) {
        let Some(field) = self.wired() else { return };
        let value = read(field);
        let (_, _, step) = range(field);
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);
        let text = format_value(field, &value);

        let mut steps = Vec::with_capacity(2);
        let button = |rect: NSRect, glyph: &str, palette: &Palette| {
            palette.tier(0.06).setFill();
            unsafe { NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 6.0, 6.0) }
                .fill();
            let font = fonts::body(fonts::VALUE_PT);
            let w = text_width(glyph, &font, &palette.fg);
            draw_text(
                glyph,
                NSPoint::new(
                    rect.origin.x + (rect.size.width - w) / 2.0,
                    rect.origin.y + (rect.size.height - fonts::VALUE_PT) / 2.0 - 2.0,
                ),
                &font,
                &palette.tier(0.72),
            );
        };

        let minus = NSRect::new(
            NSPoint::new(x, centre - sc(STEPPER_BUTTON) / 2.0),
            NSSize::new(sc(STEPPER_BUTTON), sc(STEPPER_BUTTON)),
        );
        button(minus, "\u{2212}", &palette);
        steps.push((minus, -step));

        let plus = NSRect::new(
            NSPoint::new(
                x + width - sc(STEPPER_BUTTON),
                centre - sc(STEPPER_BUTTON) / 2.0,
            ),
            NSSize::new(sc(STEPPER_BUTTON), sc(STEPPER_BUTTON)),
        );
        button(plus, "+", &palette);
        steps.push((plus, step));

        let w = text_width(&text, &font, &palette.fg);
        draw_text(
            &text,
            NSPoint::new(x + (width - w) / 2.0, centre - fonts::VALUE_PT / 2.0 - 2.0),
            &font,
            &palette.tier(0.92),
        );
        drop(palette);
        self.ivars().steps.replace(steps);
    }

    // ---- `Control::Text`: the typed row ------------------------------------------
    //
    // `bac006c` removed the previous one because it was a placeholder that could not be
    // typed into, and §1.3's rule — a dead row is worse than an absent one — is as true of
    // a control as of a row. This is the editor: focus, a caret, insert, delete both ways,
    // left/right, line start and end, paste, Enter to commit and Escape to revert.
    //
    // What it is **not** is an `NSTextField`: the standing decision is that this window
    // draws its own controls. What it deliberately does not have is **selection, undo and
    // word motion** — written down here so the next session widens it knowingly rather
    // than finding the gap by using it.

    fn is_text(&self) -> bool {
        self.wired().is_some_and(|f| control_of(f) == Control::Text)
    }

    /// The value as the file holds it, which is empty until the user names one.
    fn stored_text(&self) -> String {
        self.wired()
            .map(|field| read(field).as_text().unwrap_or_default().to_string())
            .unwrap_or_default()
    }

    fn begin_editing(&self) {
        let ivars = self.ivars();
        let text = self.stored_text();
        *ivars.draft.borrow_mut() = Line::new(text);
        ivars.editing.set(true);
        self.setNeedsDisplay(true);
    }

    /// Writes the draft through. Called by Enter and by losing focus — the two moments a
    /// typed field has that correspond to the single gesture every other control here
    /// commits on.
    fn commit_draft(&self) {
        let Some(field) = self.wired() else { return };
        if !self.ivars().editing.get() {
            return;
        }
        let draft = self.ivars().draft.borrow().text().to_string();
        if draft == self.stored_text() {
            return;
        }
        write(field, &Value::Text(draft));
        self.changed();
    }

    /// Ends the edit without writing. This is what makes `Escape` mean "throw away what I
    /// typed" on a focused field and "close the window" everywhere else on this screen —
    /// the row consumes it, so `RootView`'s own Escape never sees it.
    fn cancel_editing(&self) {
        let ivars = self.ivars();
        ivars.editing.set(false);
        *ivars.draft.borrow_mut() = Line::new(String::new());
        self.setNeedsDisplay(true);
        self.hand_focus_back();
    }

    /// Gives the keyboard back to the window's root view, which is where `⌘⇧R` and Escape
    /// are handled.
    fn hand_focus_back(&self) {
        if let Some(window) = self.window()
            && let Some(root) = window.contentView()
        {
            window.makeFirstResponder(Some(&root));
        }
    }

    /// `⌘⇧R` removes the key from the file under a row that may be mid-edit. Without this
    /// the stale draft would be written straight back out on the next blur, and the reset
    /// would appear to have been ignored.
    pub(crate) fn reload_draft(&self) {
        let ivars = self.ivars();
        if !ivars.editing.get() {
            return;
        }
        *ivars.draft.borrow_mut() = Line::new(self.stored_text());
        ivars.text_scroll.set(0.0);
    }

    /// One key while a text row holds focus. Returns whether this row consumed it; a
    /// `false` sends it up the responder chain to the window.
    fn edit_key(&self, event: &NSEvent) -> bool {
        if !self.is_text() || !self.ivars().editing.get() {
            return false;
        }
        let flags = event.modifierFlags();
        let command = flags.contains(objc2_app_kit::NSEventModifierFlags::Command);
        // `R9e-02`: shift extends every motion, option makes it a word. Both are read once
        // here and handed to `edit::Line`, which is where the arithmetic and the tests are.
        let shift = flags.contains(objc2_app_kit::NSEventModifierFlags::Shift);
        let word = flags.contains(objc2_app_kit::NSEventModifierFlags::Option);
        let chars = unsafe { event.charactersIgnoringModifiers() }
            .map(|s| s.to_string())
            .unwrap_or_default();
        let Some(first) = chars.chars().next() else {
            return false;
        };
        if command {
            return match first {
                'v' | 'V' => {
                    self.paste_into_draft();
                    true
                }
                'a' | 'A' => {
                    self.edit_draft(Line::select_all);
                    true
                }
                // One `⌘Z` per change, and no `⌘⇧Z`: a redo needs a second stack and the
                // draft already has a whole-draft way back — Escape. Written down rather
                // than left to be discovered (`R9e-02`).
                'z' | 'Z' if !shift => {
                    self.edit_draft(|draft| {
                        draft.undo();
                    });
                    true
                }
                // macOS' own line-start and line-end on a one-line field.
                '\u{f702}' => {
                    self.edit_draft(|draft| draft.caret_to_edge(false, shift));
                    true
                }
                '\u{f703}' => {
                    self.edit_draft(|draft| draft.caret_to_edge(true, shift));
                    true
                }
                // `⌘⇧R`, `⌘,`, `⌘W` — the window's, and it only gets them because this
                // returns false rather than swallowing everything with a modifier.
                _ => false,
            };
        }
        match first {
            // `\u{3}` is the numeric keypad's Enter.
            '\r' | '\n' | '\u{3}' => {
                self.commit_draft();
                self.ivars().editing.set(false);
                self.setNeedsDisplay(true);
                self.hand_focus_back();
                true
            }
            '\u{1b}' => {
                self.cancel_editing();
                true
            }
            '\u{7f}' | '\u{8}' => {
                self.edit_draft(|draft| {
                    if word {
                        draft.delete_word_back();
                    } else {
                        draft.delete_back();
                    }
                });
                true
            }
            '\u{f728}' => {
                self.edit_draft(Line::delete_forward);
                true
            }
            '\u{f702}' | '\u{f703}' => {
                let forward = first == '\u{f703}';
                self.edit_draft(|draft| {
                    if word {
                        draft.move_word(forward, shift);
                    } else {
                        draft.move_caret(forward, shift);
                    }
                });
                true
            }
            '\u{f729}' => {
                self.edit_draft(|draft| draft.caret_to_edge(false, shift));
                true
            }
            '\u{f72b}' => {
                self.edit_draft(|draft| draft.caret_to_edge(true, shift));
                true
            }
            // Tab moves focus and the vertical arrows have nowhere to go on one line.
            // Left for the window rather than eaten.
            '\t' | '\u{f700}' | '\u{f701}' => false,
            _ => {
                let mut inserted = false;
                self.edit_draft(|draft| inserted = draft.insert(&chars));
                inserted
            }
        }
    }

    /// One edit against the draft, then a repaint. The editing itself is
    /// [`edit::Line`](super::edit::Line)'s — this is only the part that has a view in it.
    fn edit_draft(&self, f: impl FnOnce(&mut Line)) {
        f(&mut self.ivars().draft.borrow_mut());
        self.setNeedsDisplay(true);
    }

    fn paste_into_draft(&self) {
        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: AppKit initialises this process-wide constant.
        let string_type = unsafe { NSPasteboardTypeString };
        if let Some(text) = pasteboard.stringForType(string_type) {
            let text = text.to_string();
            self.edit_draft(|draft| {
                draft.insert(&text);
            });
        }
    }

    /// A pill, the value or the placeholder it stands in for, and a caret when the row has
    /// focus.
    fn draw_text_field(&self, x: f64, centre: f64, width: f64) {
        let Some(field) = self.wired() else { return };
        let ivars = self.ivars();
        let editing = ivars.editing.get();
        let palette = ivars.palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);

        let stored = read(field);
        let shown = if editing {
            ivars.draft.borrow().text().to_string()
        } else {
            stored.as_text().unwrap_or_default().to_string()
        };
        // An empty value reads as the program a session would actually start, dimmed. §5
        // wants a row to say what it affects, and an empty box says nothing at all — this
        // is also what the design drew here, as `/bin/zsh` inside a pop-up.
        let placeholder = shown.is_empty() && !editing;
        let text = if placeholder {
            format_value(field, &stored)
        } else {
            shown
        };

        let rect = NSRect::new(
            NSPoint::new(x, centre - sc(TEXT_H) / 2.0),
            NSSize::new(width.max(sc(TEXT_H)), sc(TEXT_H)),
        );
        let path = unsafe {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                rect,
                sc(TEXT_RADIUS),
                sc(TEXT_RADIUS),
            )
        };
        if editing {
            Palette::wash(&palette.accent, 0.10).setFill();
        } else {
            palette.tier(0.06).setFill();
        }
        path.fill();
        // The focus ring is the accent at a selected chip's strength, so a focused field
        // reads the way a chosen chip does rather than inventing a second idiom.
        if editing {
            palette.accent.setStroke();
            path.setLineWidth(1.0);
            path.stroke();
        }

        let inner = NSRect::new(
            NSPoint::new(rect.origin.x + sc(TEXT_PAD_X), rect.origin.y),
            NSSize::new(
                (rect.size.width - 2.0 * sc(TEXT_PAD_X)).max(1.0),
                rect.size.height,
            ),
        );
        let caret_x = if editing {
            let caret = ivars.draft.borrow().caret().min(text.len());
            text_width(&text[..caret], &font, &palette.fg)
        } else {
            0.0
        };
        // Keeps the caret inside the box for a path longer than the control. Without it
        // the end of a long value is unreachable, which is the failure a fixed-width field
        // has and a scrolling one does not.
        let scroll = if editing {
            let full = text_width(&text, &font, &palette.fg);
            let mut scroll = ivars.text_scroll.get();
            if caret_x - scroll > inner.size.width {
                scroll = caret_x - inner.size.width;
            }
            if caret_x < scroll {
                scroll = caret_x;
            }
            scroll = scroll.clamp(0.0, (full - inner.size.width).max(0.0));
            ivars.text_scroll.set(scroll);
            scroll
        } else {
            ivars.text_scroll.set(0.0);
            0.0
        };

        let ink = if placeholder {
            palette.tier(0.38)
        } else {
            palette.tier(0.92)
        };
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.saveGraphicsState());
        NSBezierPath::bezierPathWithRect(inner).addClip();
        // Under the text, not over it: a selection is a background, and drawing it after
        // would hide the characters it is selecting (`R9e-02`).
        if editing
            && let Some((from, to)) = ivars.draft.borrow().selection()
            && to <= text.len()
        {
            let x0 = text_width(&text[..from], &font, &palette.fg);
            let x1 = text_width(&text[..to], &font, &palette.fg);
            Palette::wash(&palette.accent, 0.28).setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(inner.origin.x + x0 - scroll, rect.origin.y + 3.0),
                NSSize::new((x1 - x0).max(1.0), (rect.size.height - 6.0).max(1.0)),
            ));
        }
        draw_text(
            &text,
            NSPoint::new(
                inner.origin.x - scroll,
                centre - fonts::VALUE_PT / 2.0 - 2.0,
            ),
            &font,
            &ink,
        );
        if editing {
            palette.accent.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(inner.origin.x + caret_x - scroll, rect.origin.y + 3.0),
                NSSize::new(sc(CARET_W), (rect.size.height - 6.0).max(1.0)),
            ));
        }
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.restoreGraphicsState());
        drop(palette);
        ivars.text_box.set(Some(rect));
    }

    /// A press inside the box takes focus and starts one of three gestures (`R9h-05`).
    ///
    /// Plain press: caret, no selection, and the drag that may follow extends from here.
    /// Shift: extend from wherever the caret already is, which is what makes
    /// click-then-shift-click select the span between them. Second click of a double: the
    /// word under the pointer. All three are one line each, because the selection itself
    /// lives in [`Line`], where it has tests.
    fn focus_text(&self, x: f64, rect: NSRect, press: TextPress) {
        if !self.ivars().editing.get() {
            if let Some(window) = self.window() {
                window.makeFirstResponder(Some(self));
            }
            // `becomeFirstResponder` fills the draft; without focus there is nothing to
            // place a caret in.
            if !self.ivars().editing.get() {
                return;
            }
        }
        let index = self.caret_index_at(x, rect);
        // A double-click is not a drag: the word is the whole gesture, and letting the
        // pointer keep extending from it turns a mis-click into a wiped field.
        self.ivars().text_dragging.set(!press.double);
        if press.double {
            self.edit_draft(|draft| draft.select_word_at(index));
        } else if press.shift {
            self.edit_draft(|draft| draft.select_to(index));
        } else {
            self.edit_draft(|draft| draft.caret_to(index));
        }
    }

    /// One motion of a drag that began in the text box.
    ///
    /// The x alone: a drag is clamped to the one line the field holds, so leaving the box
    /// vertically keeps selecting rather than stopping — which is the behaviour of every
    /// other single-line field on the system.
    fn drag_text(&self, x: f64) {
        let Some(rect) = self.ivars().text_box.get() else {
            return;
        };
        if !self.ivars().editing.get() {
            return;
        }
        let index = self.caret_index_at(x, rect);
        self.edit_draft(|draft| draft.select_to(index));
    }

    /// Which byte of the draft the point `x` is nearest, measured prefix by prefix.
    ///
    /// **The one thing in this row that no test can reach**, and the reason the probe
    /// exists: it reads the palette, the face and the field's own scroll offset, none of
    /// which exist without a window.
    fn caret_index_at(&self, x: f64, rect: NSRect) -> usize {
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);
        let draft = self.ivars().draft.borrow().text().to_string();
        let origin = rect.origin.x + sc(TEXT_PAD_X) - self.ivars().text_scroll.get();
        // Measured prefix by prefix. With a proportional face there is no arithmetic that
        // gets this right, and the field is one short line.
        let mut best = 0usize;
        let mut best_distance = f64::MAX;
        for index in draft
            .char_indices()
            .map(|(index, _)| index)
            .chain(std::iter::once(draft.len()))
        {
            let distance = (origin + text_width(&draft[..index], &font, &palette.fg) - x).abs();
            if distance < best_distance {
                best_distance = distance;
                best = index;
            }
        }
        drop(palette);
        best
    }

    /// A click. Returns whether it landed on anything.
    fn hit(&self, point: NSPoint, commit: bool, press: TextPress) -> bool {
        let Some(field) = self.wired() else {
            return false;
        };
        let inside = |rect: &NSRect| {
            point.x >= rect.origin.x
                && point.x <= rect.origin.x + rect.size.width
                // §9's 24 pt minimum target, applied to controls drawn shorter than one.
                && point.y >= rect.origin.y - (24.0 - rect.size.height).max(0.0) / 2.0
                && point.y <= rect.origin.y + rect.size.height
                    + (24.0 - rect.size.height).max(0.0) / 2.0
        };

        if let Some(rect) = self.ivars().text_box.get()
            && inside(&rect)
        {
            if commit {
                self.focus_text(point.x, rect, press);
            }
            return true;
        }
        // Not the text box: whatever this press is, it is not a text drag. Cleared before
        // the control is decided, so a press on the slider of a row whose box was clicked
        // a moment ago cannot inherit the box's drag.
        self.ivars().text_dragging.set(false);

        // Copied out before writing: the write repaints, and a repaint re-enters `draw`,
        // which replaces this very list.
        let picked = self
            .ivars()
            .hits
            .borrow()
            .iter()
            .find(|(rect, _)| inside(rect))
            .map(|(_, value)| value.clone());
        if let Some(value) = picked {
            if commit {
                write(field, &value);
                self.changed();
            }
            return true;
        }
        let step = self
            .ivars()
            .steps
            .borrow()
            .iter()
            .find(|(rect, _)| inside(rect))
            .map(|(_, delta)| *delta);
        if let Some(delta) = step {
            if commit {
                self.nudge(delta);
            }
            return true;
        }
        if let Some(track) = self.ivars().track.get() {
            let widened = NSRect::new(
                NSPoint::new(track.origin.x, track.origin.y - 12.0),
                NSSize::new(track.size.width, track.size.height + 24.0),
            );
            if inside(&widened) {
                if commit {
                    self.set_slider(point.x, track);
                }
                return true;
            }
        }
        false
    }

    /// Moves the knob one 60 Hz step towards its target, stopping the timer when it lands.
    ///
    /// `ease` is the design's: fast out of the gate and settling in, which is what makes a
    /// switch read as thrown rather than dragged.
    fn advance_knob(&self) {
        let ivars = self.ivars();
        let (now, target) = (ivars.knob.get(), ivars.knob_target.get());
        let delta = target - now;
        // 1/60 of a second against a 180 ms journey, eased.
        let step = (1.0 / 60.0) / 0.18;
        let next = if delta.abs() <= step * 1.5 {
            target
        } else {
            now + delta.signum() * step * (0.35 + 1.3 * (1.0 - (now - target).abs()))
        };
        ivars.knob.set(next.clamp(0.0, 1.0));
        self.setNeedsDisplay(true);
        if (next - target).abs() < f64::EPSILON
            && let Some(timer) = ivars.knob_timer.borrow_mut().take()
        {
            timer.invalidate();
        }
    }

    /// Points the knob at a state, starting the timer if it has anywhere to go.
    fn aim_knob(&self, on: bool) {
        let ivars = self.ivars();
        let target = if on { 1.0 } else { 0.0 };
        ivars.knob_target.set(target);
        // First draw: land on the value rather than animating in from nowhere.
        if ivars.knob.get() < 0.0 {
            ivars.knob.set(target);
            return;
        }
        if (ivars.knob.get() - target).abs() < f64::EPSILON || ivars.knob_timer.borrow().is_some() {
            return;
        }
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                1.0 / 60.0,
                self,
                objc2::sel!(tickKnob),
                None,
                true,
            )
        };
        *ivars.knob_timer.borrow_mut() = Some(timer);
    }

    /// What every change does afterwards: repaint this row, and the window with it when
    /// the change was one the whole screen is drawn in.
    fn changed(&self) {
        self.setNeedsDisplay(true);
        let Some(field) = self.wired() else { return };
        if matches!(field, Field::Theme | Field::UiZoom) {
            super::rebuild_open_window();
        } else {
            super::repaint_open_window();
        }
    }

    fn drag_slider(&self, point: NSPoint) {
        if let Some(track) = self.ivars().track.get() {
            self.set_slider(point.x, track);
        }
    }

    fn set_slider(&self, x: f64, track: NSRect) {
        let Some(field) = self.wired() else { return };
        let (min, max, step) = range(field);
        let t = ((x - track.origin.x) / track.size.width.max(1.0)).clamp(0.0, 1.0);
        let raw = min + t * (max - min);
        let snapped = (raw / step).round() * step;
        let value = match field.default_value() {
            Value::Int(_) => Value::Int(snapped.round() as i64),
            _ => Value::Float((snapped * 100.0).round() / 100.0),
        };
        write(field, &value);
        self.changed();
    }

    fn nudge(&self, delta: f64) {
        let Some(field) = self.wired() else { return };
        let (min, max, _) = range(field);
        let now = read(field).as_float().unwrap_or(min);
        let next = (now + delta).clamp(min, max);
        let value = match field.default_value() {
            Value::Int(_) => Value::Int(next.round() as i64),
            _ => Value::Float((next * 100.0).round() / 100.0),
        };
        write(field, &value);
        self.changed();
    }
}
