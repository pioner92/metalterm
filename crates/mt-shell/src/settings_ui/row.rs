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
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSBezierPath, NSEvent,
    NSEventModifierFlags, NSGraphicsContext, NSPasteboard, NSPasteboardTypeString, NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString, NSTimer};

use mt_core::settings::{
    Control, Field, Value, choices, control_of, format_value, max_value, range,
};

use super::edit::Line;
use super::machine::Fact;
use super::screen::Stub;

use super::palette::{Palette, fonts};
use super::{
    CARET_W, CHIP_GAP, CHIP_H, CHIP_PAD_X, CHIP_RADIUS, LABEL_GAP, LABEL_STACK_GAP, PICKER_GAP,
    PICKER_NOTE_H, PICKER_ROW_H, PICKER_VISIBLE_ROWS, SLIDER_KNOB, SLIDER_TRACK, SLIDER_VALUE_GAP,
    SLIDER_W, STEPPER_BUTTON, STEPPER_GAP, STEPPER_VALUE_W, TEXT_H, TEXT_PAD_X, TEXT_RADIUS,
    TEXT_W, TOGGLE_H, TOGGLE_INSET, TOGGLE_KNOB, TOGGLE_RADIUS, TOGGLE_W, draw_text, read, sc,
    text_width, write,
};
use crate::keys;
use crate::view::guard;

fn edit_key_character(key_code: u16, chars: &str, command: bool) -> Option<char> {
    if command && !keys::is_editing_key(key_code) {
        keys::shortcut_ascii(key_code, chars)
    } else {
        chars.chars().next()
    }
}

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

/// What the Input dock restart prompt chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputDockChange {
    Restart,
    Later,
    Cancel,
}

/// Explains the only settings change that needs a process restart.
fn confirm_input_dock_change(mtm: MainThreadMarker) -> InputDockChange {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(
        "Restart Metalterm to apply Input dock?",
    ));
    alert.setInformativeText(&NSString::from_str(
        "Input dock changes take effect only after Metalterm restarts. Restarting closes any \
         active terminal sessions.",
    ));
    alert.addButtonWithTitle(&NSString::from_str("Restart now"));
    alert.addButtonWithTitle(&NSString::from_str("Later"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    match alert.runModal() {
        response if response == NSAlertFirstButtonReturn => InputDockChange::Restart,
        response if response == NSAlertSecondButtonReturn => InputDockChange::Later,
        _ => InputDockChange::Cancel,
    }
}

/// The preference is already saved if spawning the replacement process fails, so leave the
/// user with an actionable next step instead of silently keeping the old running process.
fn report_restart_failure(mtm: MainThreadMarker, error: &std::io::Error) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Couldn’t restart Metalterm"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "The Input dock preference was saved. Quit and reopen Metalterm to apply it.\n\n{error}",
    )));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.runModal();
}

/// What a row is: a real setting, or something the design draws that this build does not
/// implement yet.
pub enum Kind {
    Wired(Field),
    /// A read-only line of `THIS MACHINE`. Drawn at full strength — it is not a stub, it
    /// reports something true — and, like a stub, it takes no clicks.
    Machine(Fact),
    Stub {
        label: &'static str,
        sublabel: &'static str,
        stub: Stub,
    },
}

pub struct RowIvars {
    kind: Kind,
    palette: RefCell<Palette>,
    /// Chip rects from the last draw, in this view's coordinates — a click reads them
    /// rather than re-deriving a layout that depended on measured text.
    hits: RefCell<Vec<(NSRect, Value)>>,
    /// The slider's track from the last draw, for the same reason.
    track: Cell<Option<NSRect>>,
    /// The stepper's two buttons: minus, then plus. The value is direction, not a numeric
    /// delta, because some steppers deliberately use non-uniform stops.
    steps: RefCell<Vec<(NSRect, i8)>>,
    /// Where the toggle's knob is, 0 off … 1 on, and where it is heading.
    ///
    /// The design animates it — `transition:left .18s ease, background .18s ease` — and a
    /// switch that teleports is the one control where the jump is the whole gesture.
    knob: Cell<f64>,
    knob_target: Cell<f64>,
    knob_timer: RefCell<Option<Retained<NSTimer>>>,
    /// A proposed Input dock value, held until the pointer is released. An alert opens a
    /// nested event loop, so asking on `mouseDown:` would swallow the matching `mouseUp:`.
    pending_input_dock: Cell<Option<bool>>,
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
    /// `Control::Picker` only (`R9g-02`): whether the search list is showing.
    ///
    /// Moves with `editing`, but is not the same thing — `editing` says "this box has a
    /// draft", `picker_open` says "and the list under it is up". Both go down together
    /// on commit and on dismissal.
    picker_open: Cell<bool>,
    /// Which row of the **filtered** list is highlighted, if any. `None` until an arrow
    /// key moves it — a click commits the row under the pointer and needs no highlight.
    picker_selected: Cell<Option<usize>>,
    /// First filtered row drawn. `PICKER_VISIBLE_ROWS` show at once and this is the
    /// window's top edge over a longer list, so a machine with 200 fonts draws six rows
    /// (§1.11) rather than 200.
    picker_scroll: Cell<usize>,
    /// The resolved-face note's memo: `(what was read, what it resolved to)`, empty
    /// string standing in for "resolves to itself, nothing to show" so the cache never
    /// nests an `Option` inside the `Option` the borrow already is. Keyed on the stored
    /// text, so a redraw the value did not cause (a theme change) costs no `CTFont`.
    resolved_cache: RefCell<Option<(String, String)>>,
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
                // Any click on any row resigns whatever *other* row currently holds
                // focus, the same way `SettingsDocument::mouseDown:` does for a click on
                // empty background — a chip clicked while a picker is open on the row
                // above it must close that picker too, not only a click that misses
                // every row (`R9g-02`, the owner's second finding). Harmless when this
                // row does not itself accept first responder (every control but `Text`
                // and `Picker`): the old responder still resigns; this one just does not
                // become the new one, and `hit` below does not need it to.
                if let Some(window) = self.window() {
                    window.makeFirstResponder(Some(self));
                }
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
            guard("row mouseUp:", || {
                self.ivars().text_dragging.set(false);
                self.commit_input_dock_change();
            });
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
        ///
        /// **A picker is the exception, and it has to be**: its draft is a *search query*,
        /// not a value, and it starts empty. Committing it on blur would write that empty
        /// query over the family the user has set — a click anywhere outside the list
        /// would silently reset the font. So a picker cancels instead: the list closes and
        /// the previous choice stands, which is the owner's stated behaviour.
        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            guard("row resignFirstResponder", || {
                if self.is_picker() {
                    self.ivars().editing.set(false);
                    *self.ivars().draft.borrow_mut() = Line::new(String::new());
                    self.close_picker();
                } else {
                    self.commit_draft();
                    self.ivars().editing.set(false);
                }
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

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            guard("row performKeyEquivalent:", || {
                let command = event
                    .modifierFlags()
                    .contains(objc2_app_kit::NSEventModifierFlags::Command);
                if command && self.edit_key(event) {
                    return true;
                }
                // This row is one leaf in RootView's standard NSView traversal. A row
                // that is not editing must decline so the walk can reach the focused row
                // instead of dispatching a menu action from the first row in the document.
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            })
        }

        // No `scrollWheel:` here: the list this row opens is drawn by `RootView`'s
        // overlay (`chrome::PickerOverlayView`), a sibling of the scroll view rather
        // than content inside this row, so a wheel event over the list never reaches
        // `RowView` at all — it lands on the overlay directly.
    }
);

impl RowView {
    pub(crate) fn new(mtm: MainThreadMarker, kind: Kind) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RowIvars {
            kind,
            palette: RefCell::new(Palette::for_theme(&super::current_theme())),
            hits: RefCell::new(Vec::new()),
            track: Cell::new(None),
            steps: RefCell::new(Vec::new()),
            knob: Cell::new(-1.0),
            knob_target: Cell::new(0.0),
            knob_timer: RefCell::new(None),
            pending_input_dock: Cell::new(None),
            editing: Cell::new(false),
            draft: RefCell::new(Line::new(String::new())),
            text_scroll: Cell::new(0.0),
            text_box: Cell::new(None),
            text_dragging: Cell::new(false),
            picker_open: Cell::new(false),
            picker_selected: Cell::new(None),
            picker_scroll: Cell::new(0),
            resolved_cache: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        this
    }

    pub(crate) fn draft_for_test(&self) -> String {
        self.ivars().draft.borrow().text().to_owned()
    }

    /// The setting behind this row, if there is one.
    pub(crate) fn field(&self) -> Option<Field> {
        match self.ivars().kind {
            Kind::Wired(field) => Some(field),
            Kind::Machine(_) | Kind::Stub { .. } => None,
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
    ///
    /// Always the settings column plus its calibrated control gap. Keeping both values
    /// fixed makes every control line up while leaving the deferred-apply hint readable.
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
        if matches!(self.ivars().kind, Kind::Machine(_)) {
            // The widest value in the whole group, not this row's own: §2 draws them flush
            // to one right edge, and a box measured per row would step that edge in and
            // out down the column. `STUB_W` is the floor rather than the answer —
            // a device name is whatever the machine says it is, and the design's mock was
            // written against `Apple M3 Pro`.
            let palette = self.ivars().palette.borrow();
            let font = fonts::body(fonts::VALUE_PT);
            let widest = Fact::ALL
                .iter()
                .map(|fact| text_width(&fact.value(), &font, &palette.fg))
                .fold(sc(super::STUB_W), f64::max);
            return widest.min(width);
        }
        let Some(field) = self.wired() else {
            // A stub's control is drawn at a fixed size, so it reserves one.
            return sc(super::STUB_W);
        };
        let palette = self.ivars().palette.borrow();
        match control_of(field) {
            Control::Toggle => sc(TOGGLE_W),
            Control::Slider => sc(SLIDER_W),
            Control::Stepper => {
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
            Control::Text | Control::Picker => sc(TEXT_W),
            Control::Cards => 0.0,
        }
    }

    /// This row's height at a given width — chips wrap and a picker can be open, so it
    /// is not a constant.
    pub(crate) fn height_for(&self, width: f64) -> f64 {
        // `min-height:30px` plus the two stacked label lines, whichever is taller.
        let base = sc(super::ROW_H)
            .max(sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP) + sc(fonts::SUBLABEL_PT) + sc(8.0));
        let Some(field) = self.wired() else {
            return base;
        };
        match control_of(field) {
            Control::Chips => {
                let (_, avail) = self.control_box(width);
                let lines = self.chip_lines(avail.max(1.0)).len() as f64;
                base + (lines - 1.0).max(0.0) * (sc(CHIP_H) + sc(CHIP_GAP))
            }
            Control::Picker => base + self.picker_extra_height(),
            _ => base,
        }
    }

    /// What `Control::Picker` adds to the closed row's base height: the resolved-face
    /// note's one line, or the open list's visible rows — never both, because the note
    /// only draws while not editing and the list only draws while editing (`draw_picker`).
    /// What `Control::Picker` adds to the closed row's base height. Just the
    /// resolved-face note's one line, or nothing — the open list floats in a
    /// `RootView`-owned overlay now (§ rework below `draw_picker`), not in this row, so
    /// opening it or narrowing it by typing never moves anything below this row. The
    /// first cut grew this row's own height for the list, and the owner reported the
    /// whole document shifting under it while testing — this is the fix.
    fn picker_extra_height(&self) -> f64 {
        if !self.ivars().editing.get() && self.resolved_face_note(&self.stored_text()).is_some() {
            return sc(PICKER_NOTE_H);
        }
        0.0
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
        let field = match self.ivars().kind {
            Kind::Wired(field) => field,
            Kind::Machine(fact) => {
                self.draw_machine(fact);
                return;
            }
            Kind::Stub { .. } => {
                self.draw_stub();
                return;
            }
        };
        let palette = self.ivars().palette.borrow();

        // §2's label column: the name, and under it the sub-label that says what it does.
        // `400 11.5px` on `#e2d8c9` — the theme's own foreground, not a medium cut.
        let label_font = fonts::body(fonts::LABEL_PT);
        let sub_font = fonts::body(fonts::SUBLABEL_PT);
        let strong = palette.fg.clone();
        // `#5f5c56` is the design's metadata tier.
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

        // §6's dim tag, at the label gutter's right edge and vertically centred with the
        // control it qualifies:
        // `applies to new tabs` on a row the tab in front of you will not show, `restart
        // required` on the input dock, and `resizes the grid` on the two that move the cell.
        // `Apply` promised this tag and nothing drew it — three `Respawn` rows shipped on
        // 2026-08-18 and each silently did nothing to the open tab (`R9e-01`). Every hint fits
        // beside its label, which `an_apply_hint_fits_beside_its_label` measures rather than
        // assumes.
        if let Some(hint) = field.apply_hint() {
            let hint_x = column - text_width(hint, &sub_font, &faint);
            if hint_x > text_width(field.label(), &label_font, &strong) + sc(LABEL_GAP) {
                super::draw_text_clipped(
                    hint,
                    NSRect::new(
                        NSPoint::new(
                            hint_x,
                            bounds.size.height / 2.0 - (sc(fonts::SUBLABEL_PT) + 4.0) / 2.0,
                        ),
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
            // Not `centre`: like `draw_chips`, this control can be taller than the base
            // row (the note line, or the open list), and `centre` is the *whole* row's
            // middle — drawing the closed box against it would slide the box down as
            // the list grows. `draw_picker` anchors its own box from the top instead.
            Control::Picker => self.draw_picker(x, avail),
            Control::Cards => {}
        }
    }

    /// One of `THIS MACHINE`'s read-only lines.
    ///
    /// A stub in shape only: same label column, same right-aligned value. It is drawn at
    /// the wired rows' full strength because it is not a placeholder — the number is read
    /// from this process as the row draws. The value is clipped to the control box, and
    /// `a_machine_value_fits_the_designs_column` measures the formats against the width the
    /// design reserved — a device name is whatever the machine says it is, and
    /// `Apple M3 Pro` is one of the short ones.
    fn draw_machine(&self, fact: Fact) {
        let bounds = self.bounds();
        let palette = self.ivars().palette.borrow();
        let label_font = fonts::body(fonts::LABEL_PT);
        let sub_font = fonts::body(fonts::SUBLABEL_PT);
        let faint = palette.tier(0.38);
        let (x, width) = self.control_box(bounds.size.width);
        let column = (x - sc(LABEL_GAP)).max(0.0);
        let note = fact.note();
        // Centred on what is actually drawn. `draw_stub` centres a two-line stack because
        // a stub always has two — it substitutes `not wired yet` for an empty sub-label —
        // but `GPU` and `Backend` have no note at all, and centring their one line as if a
        // second were under it lifts the label clear of the value beside it.
        let stack = if note.is_empty() {
            sc(fonts::LABEL_PT)
        } else {
            sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP) + sc(fonts::SUBLABEL_PT)
        };
        let top = (bounds.size.height - stack).max(0.0) / 2.0;
        super::draw_text_clipped(
            fact.label(),
            NSRect::new(
                NSPoint::new(0.0, top),
                NSSize::new(column, sc(fonts::LABEL_PT) + 4.0),
            ),
            &label_font,
            &palette.fg,
        );
        if !note.is_empty() {
            super::draw_text_clipped(
                note,
                NSRect::new(
                    NSPoint::new(0.0, top + sc(fonts::LABEL_PT) + sc(LABEL_STACK_GAP)),
                    NSSize::new(column, sc(fonts::SUBLABEL_PT) + 4.0),
                ),
                &sub_font,
                &faint,
            );
        }

        // Right-aligned in the control box, on the metadata tier: it reads as a reported
        // value rather than as something that can be moved.
        let font = fonts::body(fonts::VALUE_PT);
        let value = fact.value();
        let w = text_width(&value, &font, &palette.fg).min(width);
        super::draw_text_clipped(
            &value,
            NSRect::new(
                NSPoint::new(
                    x + width - w,
                    bounds.size.height / 2.0 - fonts::VALUE_PT / 2.0 - 2.0,
                ),
                NSSize::new(w, sc(fonts::VALUE_PT) + 4.0),
            ),
            &font,
            &faint,
        );
    }

    /// A row the design draws and this build does not implement.
    ///
    /// Dimmed, and its sub-label replaced with `not wired yet`. The design wants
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
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, radius, radius).fill();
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
                        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                            rect,
                            sc(CHIP_RADIUS),
                            sc(CHIP_RADIUS),
                        )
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
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect,
                    sc(TOGGLE_H) / 2.0,
                    sc(TOGGLE_H) / 2.0,
                )
                .fill();
                let inset = 2.0;
                let d = sc(TOGGLE_H) - 2.0 * inset;
                let knob_x = if on { sc(TOGGLE_W) - d - inset } else { inset };
                // The knob carries no accent even when the switch reads on: a switch that
                // cannot be thrown should not look like the live one two rows above it.
                off.setFill();
                NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                    NSPoint::new(rect.origin.x + knob_x, rect.origin.y + inset),
                    NSSize::new(d, d),
                ))
                .fill();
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
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            track,
            sc(TOGGLE_RADIUS),
            sc(TOGGLE_RADIUS),
        );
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
        NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
            NSPoint::new(track.origin.x + knob_x, track.origin.y + inset),
            NSSize::new(d, d),
        ))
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
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect,
                    sc(CHIP_RADIUS),
                    sc(CHIP_RADIUS),
                )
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

        // Reserve against the row's widest value, not its current one, so the track keeps
        // its length while the value changes. Blur is the sole slider whose minimum label
        // (`Off`) is wider than its numeric maximum; keep every other row on the original
        // one-format/one-measure hot path.
        let widest = format_value(field, &max_value(field));
        let mut reserve = text_width(&widest, &font, &palette.fg);
        if field == Field::BackgroundBlur {
            reserve = reserve.max(text_width("Off", &font, &palette.fg));
        }
        let track_w = (width - reserve - sc(SLIDER_VALUE_GAP)).max(sc(SLIDER_TRACK));
        let track = NSRect::new(
            NSPoint::new(x, centre - sc(SLIDER_TRACK) / 2.0),
            NSSize::new(track_w, sc(SLIDER_TRACK)),
        );
        palette.tier(0.12).setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            track,
            sc(SLIDER_TRACK) / 2.0,
            sc(SLIDER_TRACK) / 2.0,
        )
        .fill();

        let t = ((now - min) / (max - min)).clamp(0.0, 1.0);
        palette.accent.setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            NSRect::new(
                track.origin,
                NSSize::new((track_w * t).max(sc(SLIDER_TRACK)), sc(SLIDER_TRACK)),
            ),
            sc(SLIDER_TRACK) / 2.0,
            sc(SLIDER_TRACK) / 2.0,
        )
        .fill();

        palette.fg.setFill();
        NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
            NSPoint::new(
                x + track_w * t - sc(SLIDER_KNOB) / 2.0,
                centre - sc(SLIDER_KNOB) / 2.0,
            ),
            NSSize::new(sc(SLIDER_KNOB), sc(SLIDER_KNOB)),
        ))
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
        let (min, _, _) = range(field);
        let now = value.as_float().unwrap_or(min);
        let can_minus = mt_core::settings::can_nudge_stepper_value(field, now, -1);
        let can_plus = mt_core::settings::can_nudge_stepper_value(field, now, 1);
        let palette = self.ivars().palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);
        let text = format_value(field, &value);

        let mut steps = self.ivars().steps.borrow_mut();
        steps.clear();
        steps.reserve_exact(2);
        let button = |rect: NSRect, glyph: &str, enabled: bool, palette: &Palette| {
            palette.tier(if enabled { 0.06 } else { 0.025 }).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 6.0, 6.0).fill();
            let font = fonts::body(fonts::VALUE_PT);
            let w = text_width(glyph, &font, &palette.fg);
            draw_text(
                glyph,
                NSPoint::new(
                    rect.origin.x + (rect.size.width - w) / 2.0,
                    rect.origin.y + (rect.size.height - fonts::VALUE_PT) / 2.0 - 2.0,
                ),
                &font,
                &palette.tier(if enabled { 0.72 } else { 0.24 }),
            );
        };

        let minus = NSRect::new(
            NSPoint::new(x, centre - sc(STEPPER_BUTTON) / 2.0),
            NSSize::new(sc(STEPPER_BUTTON), sc(STEPPER_BUTTON)),
        );
        button(minus, "\u{2212}", can_minus, &palette);
        if can_minus {
            steps.push((minus, -1));
        }

        let plus = NSRect::new(
            NSPoint::new(
                x + width - sc(STEPPER_BUTTON),
                centre - sc(STEPPER_BUTTON) / 2.0,
            ),
            NSSize::new(sc(STEPPER_BUTTON), sc(STEPPER_BUTTON)),
        );
        button(plus, "+", can_plus, &palette);
        if can_plus {
            steps.push((plus, 1));
        }

        let w = text_width(&text, &font, &palette.fg);
        draw_text(
            &text,
            NSPoint::new(x + (width - w) / 2.0, centre - fonts::VALUE_PT / 2.0 - 2.0),
            &font,
            &palette.tier(0.92),
        );
        drop(palette);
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
    //
    // `Control::Picker` (`R9g-02`) is everything below plus a **native `NSMenu`** hung
    // off the chevron: `is_text`, `editing`, `draft` and every method in this section are
    // shared rather than duplicated, so the typed half is literally the same code path
    // and `R9b-05`'s free-text entry cannot regress. The list half owns no state at all
    // — see `open_font_menu` next to `draw_picker`.

    /// True for `Control::Text` **and** `Control::Picker` — every row with a draft. The
    /// picker is the text row plus a list, not a second input path (`R9g-02`): widening
    /// this one predicate is what keeps focus, paste, `⌘⇧R` and Escape working for it
    /// without duplicating any of them.
    fn is_text(&self) -> bool {
        self.wired()
            .is_some_and(|f| matches!(control_of(f), Control::Text | Control::Picker))
    }

    fn is_picker(&self) -> bool {
        self.wired()
            .is_some_and(|f| control_of(f) == Control::Picker)
    }

    /// The value as the file holds it, which is empty until the user names one.
    fn stored_text(&self) -> String {
        self.wired()
            .map(|field| read(field).as_text().unwrap_or_default().to_string())
            .unwrap_or_default()
    }

    fn begin_editing(&self) {
        let ivars = self.ivars();
        // A picker opens as a **search box**, not as the value: the draft starts empty
        // so the list shows everything and the first keystroke filters rather than
        // appending to a name already in the box. The stored value is not lost — it is
        // what the box falls back to displaying if the list is dismissed without a
        // choice (`cancel_editing`), which is the owner's stated behaviour.
        let text = if self.is_picker() {
            String::new()
        } else {
            self.stored_text()
        };
        *ivars.draft.borrow_mut() = Line::new(text);
        ivars.editing.set(true);
        if self.is_picker() {
            ivars.picker_open.set(true);
            ivars.picker_selected.set(None);
            ivars.picker_scroll.set(0);
            // The resolved-face note is gated on `!editing`, so taking focus can change
            // this row's own height by one line.
            self.relayout_document();
            self.show_picker_list();
        }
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
    ///
    /// For a picker this is also what a click outside the list does: the list closes and
    /// the family that was set stays set. The draft is emptied rather than written, so
    /// the box goes back to drawing the stored value.
    fn cancel_editing(&self) {
        let ivars = self.ivars();
        ivars.editing.set(false);
        *ivars.draft.borrow_mut() = Line::new(String::new());
        self.close_picker();
        self.setNeedsDisplay(true);
        self.hand_focus_back();
    }

    /// Closes the search list and forgets where it was scrolled to. A no-op on every
    /// other control, since `picker_open` is only ever set for a picker.
    fn close_picker(&self) {
        let ivars = self.ivars();
        if !ivars.picker_open.get() {
            return;
        }
        ivars.picker_open.set(false);
        ivars.picker_selected.set(None);
        ivars.picker_scroll.set(0);
        // The resolved-face note can come back now that editing has ended.
        self.relayout_document();
        super::with_root(|root| root.hide_picker());
    }

    /// Shows the list, or re-syncs it after a keystroke, an arrow or a scroll notch.
    ///
    /// The list is drawn by a `RootView`-owned sibling of the scroll view rather than
    /// inside this row, so opening it moves nothing in the document (the owner's first
    /// finding — an inline list "moves the entire layout instead of acting like a drop-down"). While it is
    /// up the document refuses to scroll (`SettingsDocument::scrollWheel:`), which is
    /// what keeps the list attached to its row without re-anchoring it on every frame.
    fn show_picker_list(&self) {
        let rows = self.picker_matches().len().clamp(1, PICKER_VISIBLE_ROWS);
        let box_y = (sc(super::ROW_H) - sc(TEXT_H)) / 2.0;
        let (x, width) = self.control_box(self.bounds().size.width);
        let below_box = NSRect::new(
            NSPoint::new(x, box_y + sc(TEXT_H) + sc(PICKER_GAP)),
            NSSize::new(width.max(sc(TEXT_H)), rows as f64 * sc(PICKER_ROW_H)),
        );
        super::with_root(|root| {
            let anchor = self.convertRect_toView(below_box, Some(root));
            root.show_picker(self, anchor);
        });
    }

    /// Marks the settings document — this row's superview — as needing a new layout
    /// pass, which is what re-measures `height_for` and reflows every row below this
    /// one. `SettingsDocument` already relies on exactly this call from inside itself
    /// (`show`, `retheme`); a row that needs the same thing just reaches one view up.
    fn relayout_document(&self) {
        if let Some(superview) = unsafe { self.superview() } {
            superview.setNeedsLayout(true);
        }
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
        let chars = event
            .charactersIgnoringModifiers()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let first = edit_key_character(event.keyCode(), &chars, command);
        let Some(first) = first else {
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
                if self.is_picker() {
                    // A highlighted row wins; failing that, the single remaining match,
                    // because narrowing to one and pressing Return is the whole gesture.
                    // Failing *that*, the typed text goes through as free text — which is
                    // what keeps a family this machine does not have committable at all
                    // and stops `R9b-05`'s fallback from becoming unreachable.
                    let matches = self.picker_matches();
                    let chosen = self
                        .ivars()
                        .picker_selected
                        .get()
                        .and_then(|index| matches.get(index))
                        .or(if matches.len() == 1 {
                            matches.first()
                        } else {
                            None
                        })
                        .cloned();
                    match chosen {
                        Some(name) => self.commit_picker_value(&name),
                        None => {
                            let typed = self.ivars().draft.borrow().text().to_string();
                            if !typed.trim().is_empty() {
                                self.commit_picker_value(&typed);
                            } else {
                                self.cancel_editing();
                            }
                        }
                    }
                    return true;
                }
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
            '\u{f700}' if self.is_picker() && self.ivars().picker_open.get() => {
                self.move_picker_selection(-1);
                true
            }
            '\u{f701}' if self.is_picker() && self.ivars().picker_open.get() => {
                self.move_picker_selection(1);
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
        // A keystroke in the search box changes what matches, so the list's height and
        // contents both move. The highlight is dropped rather than kept: the row it
        // pointed at is not necessarily in the narrowed list any more, and holding an
        // index across a filter change is how a picker commits the wrong family.
        if self.is_picker() && self.ivars().picker_open.get() {
            self.ivars().picker_selected.set(None);
            self.ivars().picker_scroll.set(0);
            self.show_picker_list();
        }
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

    /// The families the search box currently matches — everything while it is empty,
    /// which is the state the list opens in.
    ///
    /// Recomputed rather than cached, the same choice `chip_lines` makes for Chips: one
    /// substring pass over a few dozen names, run on a keystroke or a draw this row had
    /// already scheduled, never per frame.
    pub(crate) fn picker_matches(&self) -> Vec<String> {
        let families = super::monospace_families();
        let query = self.ivars().draft.borrow().text().to_string();
        mt_atlas::font::filter_families(&families, &query)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Which filtered row the arrows have highlighted, for the list to draw.
    pub(crate) fn picker_selected(&self) -> Option<usize> {
        self.ivars().picker_selected.get()
    }

    /// The first filtered row the list should draw, clamped here against the **current**
    /// match count and written back. One place does the clamp, so a filter that just
    /// narrowed past the old scroll position corrects itself the next time anything
    /// asks rather than every caller having to remember.
    pub(crate) fn picker_scroll(&self) -> usize {
        let max_scroll = self
            .picker_matches()
            .len()
            .saturating_sub(PICKER_VISIBLE_ROWS);
        let scroll = self.ivars().picker_scroll.get().min(max_scroll);
        self.ivars().picker_scroll.set(scroll);
        scroll
    }

    /// A family chosen from the list — by click, or by Return on a highlighted row.
    ///
    /// Writes through the **same** `Field::FontFamily` path typed text does (`Apply::Regrid`
    /// → `regrid_font`), never a second commit route. The box then shows the chosen name,
    /// because the draft is dropped and the stored value is what it draws when idle.
    pub(crate) fn commit_picker_value(&self, name: &str) {
        let Some(field) = self.wired() else { return };
        write(field, &Value::Text(name.to_string()));
        self.ivars().editing.set(false);
        *self.ivars().draft.borrow_mut() = Line::new(String::new());
        self.close_picker();
        self.changed();
        self.hand_focus_back();
    }

    /// One arrow key: moves the highlight through the filtered list, wrapping at both
    /// ends, and scrolls only as far as it must to keep the highlight visible.
    fn move_picker_selection(&self, delta: isize) {
        let ivars = self.ivars();
        let matches = self.picker_matches();
        if matches.is_empty() {
            ivars.picker_selected.set(None);
            self.show_picker_list();
            return;
        }
        let len = matches.len() as isize;
        let next = match ivars.picker_selected.get() {
            Some(current) => (current as isize + delta).rem_euclid(len),
            None if delta >= 0 => 0,
            None => len - 1,
        } as usize;
        ivars.picker_selected.set(Some(next));
        let scroll = ivars.picker_scroll.get();
        if next < scroll {
            ivars.picker_scroll.set(next);
        } else if next >= scroll + PICKER_VISIBLE_ROWS {
            ivars.picker_scroll.set(next + 1 - PICKER_VISIBLE_ROWS);
        }
        self.show_picker_list();
    }

    /// One scroll notch over the list: moves the visible window without moving the
    /// highlight. A wheel gesture is "let me look further down"; only an arrow key means
    /// "and this is the one". `picker_scroll` clamps the upper end, so an over-scroll
    /// settles at the last row instead of needing a bound here.
    pub(crate) fn nudge_picker_scroll(&self, delta: isize) {
        let ivars = self.ivars();
        let scroll = ivars.picker_scroll.get() as isize;
        ivars.picker_scroll.set((scroll + delta).max(0) as usize);
        self.show_picker_list();
    }

    /// The resolved-face note for `text` (the stored value, never the draft): `None`
    /// when there is nothing to say, cached so a redraw the value did not cause — a
    /// theme change repaints every row — does not reopen a `CTFont`.
    fn resolved_face_note(&self, text: &str) -> Option<String> {
        let mut cache = self.ivars().resolved_cache.borrow_mut();
        if let Some((cached_input, cached_result)) = cache.as_ref()
            && cached_input == text
        {
            return (!cached_result.is_empty()).then(|| cached_result.clone());
        }
        let result = mt_atlas::font::resolved_family_if_different(text);
        *cache = Some((text.to_string(), result.clone().unwrap_or_default()));
        result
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
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            rect,
            sc(TEXT_RADIUS),
            sc(TEXT_RADIUS),
        );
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

    /// `Control::Picker` (`R9g-02`): the same box `draw_text_field` draws — current
    /// value, or the draft while editing — plus a chevron, a resolved-face note when the
    /// stored name does not resolve to itself, and (while open) the filtered list under
    /// it. Anchored from the row's own fixed base height rather than `centre`, the same
    /// reason `draw_chips` does not take one: this control can be taller than the row.
    fn draw_picker(&self, x: f64, width: f64) {
        let Some(field) = self.wired() else { return };
        let ivars = self.ivars();
        let editing = ivars.editing.get();
        let palette = ivars.palette.borrow();
        let font = fonts::body(fonts::VALUE_PT);

        let box_y = (sc(super::ROW_H) - sc(TEXT_H)) / 2.0;
        let stored = read(field);
        let shown = if editing {
            ivars.draft.borrow().text().to_string()
        } else {
            stored.as_text().unwrap_or_default().to_string()
        };
        // Three states, and the middle one is what makes this a search box rather than a
        // text field: idle shows the family in force; **open with nothing typed shows
        // `Search`**, dim, because the draft is cleared on open so the whole list is
        // offered; open with something typed shows the query.
        let placeholder = shown.is_empty();
        let text = if !placeholder {
            shown
        } else if editing {
            String::from("Search")
        } else {
            format_value(field, &stored)
        };

        let rect = NSRect::new(
            NSPoint::new(x, box_y),
            NSSize::new(width.max(sc(TEXT_H)), sc(TEXT_H)),
        );
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            rect,
            sc(TEXT_RADIUS),
            sc(TEXT_RADIUS),
        );
        if editing {
            Palette::wash(&palette.accent, 0.10).setFill();
        } else {
            palette.tier(0.06).setFill();
        }
        path.fill();
        if editing {
            palette.accent.setStroke();
            path.setLineWidth(1.0);
            path.stroke();
        }

        // The chevron: this box opens a list, which a plain text field does not, and
        // the one glyph is the whole affordance for that difference.
        let chevron_w = text_width("\u{25be}", &font, &palette.fg);
        let inner = NSRect::new(
            NSPoint::new(rect.origin.x + sc(TEXT_PAD_X), rect.origin.y),
            NSSize::new(
                (rect.size.width - 2.0 * sc(TEXT_PAD_X) - chevron_w - 4.0).max(1.0),
                rect.size.height,
            ),
        );
        let ink = if placeholder {
            palette.tier(0.38)
        } else {
            palette.tier(0.92)
        };
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.saveGraphicsState());
        NSBezierPath::bezierPathWithRect(inner).addClip();
        let text_y = box_y + (sc(TEXT_H) - fonts::VALUE_PT) / 2.0 - 2.0;
        draw_text(&text, NSPoint::new(inner.origin.x, text_y), &font, &ink);
        if editing {
            // Measured against the draft, never against `text`: while the box reads
            // `Search` the draft is empty, so the caret belongs at the left edge rather
            // than after a word the user did not type.
            let draft = ivars.draft.borrow().text().to_string();
            let caret = ivars.draft.borrow().caret().min(draft.len());
            let caret_x = text_width(&draft[..caret], &font, &palette.fg);
            palette.accent.setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(inner.origin.x + caret_x, rect.origin.y + 3.0),
                NSSize::new(sc(CARET_W), (rect.size.height - 6.0).max(1.0)),
            ));
        }
        NSGraphicsContext::currentContext().inspect(|ctx| ctx.restoreGraphicsState());
        draw_text(
            "\u{25be}",
            NSPoint::new(
                rect.origin.x + rect.size.width - sc(TEXT_PAD_X) - chevron_w,
                text_y,
            ),
            &font,
            &palette.tier(0.38),
        );
        ivars.text_box.set(Some(rect));

        // The resolved-face note: only in the closed state, and only when there is
        // something to say — a name that already names the resolved family draws
        // nothing here, which is what keeps the common case quiet.
        if !editing && !placeholder {
            drop(palette);
            if let Some(resolved) = self.resolved_face_note(&text) {
                let palette = ivars.palette.borrow();
                let note_font = fonts::body(fonts::SUBLABEL_PT);
                draw_text(
                    &format!("\u{2192} {resolved}"),
                    NSPoint::new(rect.origin.x, box_y + sc(TEXT_H) + 2.0),
                    &note_font,
                    &palette.tier(0.42),
                );
            }
        } else {
            drop(palette);
        }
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
                // A picker's box is one target, not two: clicking anywhere in it opens
                // the search list — which is the owner's stated behaviour ("clicking opens
                // the list and leaves the input empty"). `focus_text` would
                // place a caret in a draft that `begin_editing` has just emptied, so it
                // is skipped; taking focus is what opens the list.
                if self.is_picker() {
                    if let Some(window) = self.window() {
                        window.makeFirstResponder(Some(self));
                    }
                } else {
                    self.focus_text(point.x, rect, press);
                }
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
                if field == Field::InputDock {
                    self.ivars().pending_input_dock.set(value.as_bool());
                } else {
                    write(field, &value);
                    self.changed();
                }
            }
            return true;
        }
        let step = self
            .ivars()
            .steps
            .borrow()
            .iter()
            .find(|(rect, _)| inside(rect))
            .map(|(_, direction)| *direction);
        if let Some(direction) = step {
            if commit {
                self.nudge(direction);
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

    /// Completes an Input dock toggle after the pointer is released.
    ///
    /// The choice is deliberately made before writing. `Cancel` must leave both the file
    /// and the currently drawn switch alone, while `Later` keeps the new preference for
    /// the next launch and `Restart now` can safely spawn a successor before this process
    /// closes its terminal sessions.
    fn commit_input_dock_change(&self) {
        let Some(enabled) = self.ivars().pending_input_dock.take() else {
            return;
        };
        match confirm_input_dock_change(
            MainThreadMarker::new().expect("Input dock confirmation must run on the main thread"),
        ) {
            InputDockChange::Cancel => self.setNeedsDisplay(true),
            InputDockChange::Later => {
                write(Field::InputDock, &Value::Bool(enabled));
                self.changed();
            }
            InputDockChange::Restart => {
                write(Field::InputDock, &Value::Bool(enabled));
                self.changed();
                let mtm = MainThreadMarker::new()
                    .expect("Input dock restart must run on the main thread");
                if let Err(error) = crate::app::restart(mtm) {
                    report_restart_failure(mtm, &error);
                }
            }
        }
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

    fn nudge(&self, direction: i8) {
        let Some(field) = self.wired() else { return };
        let (min, _, _) = range(field);
        let now = read(field).as_float().unwrap_or(min);
        let next = mt_core::settings::nudge_stepper_value(field, now, direction);
        let value = match field.default_value() {
            Value::Int(_) => Value::Int(next.round() as i64),
            _ => Value::Float((next * 100.0).round() / 100.0),
        };
        write(field, &value);
        self.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_edit_commands_follow_shortcut_identity_but_typed_text_does_not() {
        for (key_code, russian, expected) in [
            (keys::vk::A, "ф", 'a'),
            (keys::vk::V, "м", 'v'),
            (keys::vk::Z, "я", 'z'),
        ] {
            assert_eq!(edit_key_character(key_code, russian, true), Some(expected));
            assert_eq!(
                edit_key_character(key_code, russian, false),
                russian.chars().next()
            );
        }

        assert_eq!(
            edit_key_character(keys::vk::S, "o", true),
            Some('o'),
            "Dvorak remains logical in a settings field"
        );
        assert_eq!(edit_key_character(keys::vk::A, "日本", false), Some('日'));
        assert_eq!(
            edit_key_character(keys::vk::LEFT, "\u{f702}", true),
            Some('\u{f702}'),
            "Command-arrow remains a settings-field caret command"
        );
    }
}
